import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import {
  cancelCatalogSearch,
  nextCatalogPage,
  sourceIdKey,
  sources,
  startCatalogSearch,
} from "../shared/ipc/catalog";
import type { Filters, Source } from "../shared/ipc/catalog";
import { normalizeIpcError } from "../shared/ipc/app-error";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { EmptyState, SearchInput } from "../shared/ui/Spatial";
import {
  applyUpdate,
  pageToRequest,
  pendingPage,
  pendingSearch,
} from "./catalog-state";
import type { SearchState } from "./catalog-state";
import { CatalogFilters, sourceName } from "./CatalogFilters";
import { CatalogResults } from "./CatalogResults";
import { InstallationPreviewPanel } from "./InstallationPreviewPanel";
import { useDraftPreview } from "./draft-preview";
import { catalogViews } from "./catalog-layout";
import type { CatalogCard, CatalogView } from "./catalog-layout";
import type { Card } from "../shared/ipc/catalog";

const ProjectPage = lazy(() => import("./ProjectPage"));
const emptyCards: Card[] = [];
const viewLabels = {
  grid: "catalogGrid",
  list: "catalogList",
  table: "catalogTable",
} as const;

export function CatalogPage({ visible }: { visible: boolean }) {
  const t = useTranslate();
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Source[]>([...sources]);
  const [filters, setFilters] = useState<Filters>({});
  const [state, setState] = useState<SearchState>();
  const [view, setView] = useState<CatalogView>("grid");
  const [opened, setOpened] = useState<string>();
  const draftModel = useDraftPreview();
  const draftProjectKeys = new Set(
    draftModel.draft.selections.map((item) => sourceIdKey(item.project)),
  );
  const savedScroll = useRef<number>(undefined);
  const focusOnReturn = useRef<HTMLButtonElement>(undefined);
  const project =
    opened &&
    state?.cards.find((card) =>
      (card.listings ?? [card]).some(
        (listing) => sourceIdKey(listing.id) === opened,
      ),
    );

  const openProject = useCallback(
    (card: CatalogCard, trigger: HTMLButtonElement) => {
      savedScroll.current = window.scrollY;
      focusOnReturn.current = trigger;
      setOpened(sourceIdKey(card.id));
    },
    [],
  );

  useLayoutEffect(() => {
    if (project || !visible || savedScroll.current === undefined) return;
    focusOnReturn.current?.focus({ preventScroll: true });
    window.scrollTo({ top: savedScroll.current, behavior: "instant" });
    savedScroll.current = undefined;
    focusOnReturn.current = undefined;
  }, [project, visible]);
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

  function changeFilters(next: Filters) {
    invalidate();
    setFilters(next);
  }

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

  const catalog = (
    <section className="catalog" hidden={Boolean(project)}>
      <label htmlFor="catalog-query">{t("catalogQuery")}</label>
      <SearchInput
        id="catalog-query"
        placeholder={t("catalogSearchHint")}
        value={query}
        maxLength={128}
        onChange={(event) => {
          invalidate();
          setQuery(event.target.value);
        }}
      />
      <fieldset className="catalog-sources">
        <legend>{t("catalogSources")}</legend>
        {sources.map((source) => (
          <label key={source}>
            <input
              type="checkbox"
              checked={selected.includes(source)}
              onChange={(event) => {
                invalidate();
                const checked = event.target.checked;
                if (
                  !checked &&
                  filters.categories?.ids.some(
                    (entry) => entry.source === source,
                  )
                ) {
                  setFilters({ ...filters, categories: undefined });
                }
                setSelected((current) =>
                  checked
                    ? [...current, source]
                    : current.filter((entry) => entry !== source),
                );
              }}
            />
            {sourceName(source, t)}
          </label>
        ))}
      </fieldset>
      <CatalogFilters
        filters={filters}
        selected={selected}
        onChange={changeFilters}
      />
      {selected.length === 0 && <p role="status">{t("catalogChooseSource")}</p>}
      {canSearch && (
        <ul className="catalog-statuses" aria-live="polite">
          {selected.map((source) => {
            const outcome = state?.statuses[source];
            const page = pageToRequest(outcome);
            const hasCards = state?.listings.some(
              (card) => card.id.source === source,
            );
            return (
              <li key={source}>
                <strong>{sourceName(source, t)}</strong>
                {outcome?.status === "error" ? (
                  <ErrorState
                    error={outcome.error}
                    onRetry={
                      page === undefined
                        ? undefined
                        : () => loadPage(source, page)
                    }
                  />
                ) : (
                  <span>
                    {outcome?.status === "unavailable"
                      ? t("catalogUnavailable")
                      : outcome?.status === "ready"
                        ? t(
                            hasCards
                              ? "catalogReady"
                              : outcome.next === "more"
                                ? "catalogPageEmpty"
                                : constrained
                                  ? "catalogFilteredEmpty"
                                  : "catalogEmpty",
                          )
                        : t("catalogLoading")}
                  </span>
                )}
                {outcome?.status === "ready" && outcome.next !== "more" && (
                  <span>
                    {t(
                      outcome.next === "end"
                        ? "catalogEnd"
                        : outcome.next === "limited"
                          ? "catalogLimited"
                          : "catalogUnknown",
                    )}
                  </span>
                )}
                {((outcome?.status === "ready" && outcome.next === "more") ||
                  (outcome?.status === "loading" && outcome.page > 1)) && (
                  <button
                    type="button"
                    aria-disabled={page === undefined}
                    onClick={() => {
                      if (page !== undefined) loadPage(source, page);
                    }}
                  >
                    {t("catalogMore")}
                  </button>
                )}
              </li>
            );
          })}
        </ul>
      )}
      <label className="catalog-view-picker">
        {t("catalogView")}
        <select
          value={view}
          onChange={(event) => {
            const next = catalogViews.find(
              (option) => option === event.target.value,
            );
            if (next) setView(next);
          }}
        >
          {catalogViews.map((option) => (
            <option value={option} key={option}>
              {t(viewLabels[option])}
            </option>
          ))}
        </select>
      </label>
      {!canSearch && selected.length > 0 && (
        <EmptyState>{t("catalogSearchEmpty")}</EmptyState>
      )}
      <CatalogResults
        key={state?.id}
        cards={state?.cards ?? emptyCards}
        view={view}
        visible={visible && !project}
        onOpen={openProject}
      />
    </section>
  );
  return (
    <>
      <InstallationPreviewPanel model={draftModel} />
      {catalog}
      {project && (
        <Suspense fallback={<LoadingState label={t("projectLoading")} />}>
          <ProjectPage
            card={project}
            onBack={() => setOpened(undefined)}
            onAddToDraft={draftModel.addSelection}
            draftProjectKeys={draftProjectKeys}
          />
        </Suspense>
      )}
    </>
  );
}
