import { useEffect, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import {
  cancelCatalogSearch,
  sources,
  startCatalogSearch,
} from "../shared/ipc/catalog";
import type { Source } from "../shared/ipc/catalog";
import { ErrorState } from "../shared/ui/RequestStatus";
import { applyUpdate, pendingSearch } from "./catalog-state";
import type { SearchState } from "./catalog-state";

const sourceNames = {
  modrinth: "Modrinth",
  curseforge: "CurseForge",
  local: "catalogLocal",
} as const;

export function CatalogPage() {
  const t = useTranslate();
  const [query, setQuery] = useState("");
  const [selected, setSelected] = useState<Source[]>([...sources]);
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<SearchState>();
  const active = useRef<string>(undefined);

  function invalidate() {
    const id = active.current;
    active.current = undefined;
    if (id) void cancelCatalogSearch(id);
    setState(undefined);
  }

  useEffect(() => {
    const text = query.trim();
    if (!text || selected.length === 0) return;
    const id = crypto.randomUUID();
    active.current = id;
    const timer = window.setTimeout(() => {
      if (active.current !== id) return;
      setState(pendingSearch(id, selected));
      void startCatalogSearch(
        { requestId: id, query: text, sources: selected },
        (update) =>
          setState((current) => current && applyUpdate(current, update)),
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
  }, [query, selected, attempt]);

  const sourceName = (source: Source) =>
    source === "local" ? t(sourceNames.local) : sourceNames[source];
  const retry = () => {
    invalidate();
    setAttempt((previous) => previous + 1);
  };

  return (
    <section className="catalog">
      <label htmlFor="catalog-query">{t("catalogQuery")}</label>
      <input
        id="catalog-query"
        type="search"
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
                setSelected((current) =>
                  checked
                    ? [...current, source]
                    : current.filter((entry) => entry !== source),
                );
              }}
            />
            {sourceName(source)}
          </label>
        ))}
      </fieldset>
      {selected.length === 0 && <p role="status">{t("catalogChooseSource")}</p>}
      {query.trim() && selected.length > 0 && (
        <ul className="catalog-statuses" aria-live="polite">
          {selected.map((source) => {
            const outcome = state?.statuses[source];
            return (
              <li key={source}>
                <strong>{sourceName(source)}</strong>
                {outcome?.status === "error" ? (
                  <ErrorState error={outcome.error} onRetry={retry} />
                ) : (
                  <span>
                    {outcome?.status === "unavailable"
                      ? t("catalogUnavailable")
                      : outcome?.status === "ready"
                        ? t(
                            outcome.projects.length
                              ? "catalogReady"
                              : "catalogEmpty",
                          )
                        : t("catalogLoading")}
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}
      <ul className="catalog-results" aria-label={t("catalogResults")}>
        {state?.cards.map((card) => (
          <li className="info-panel catalog-card" key={JSON.stringify(card.id)}>
            <h2 title={card.title}>{card.title}</h2>
            <span>{sourceName(card.id.source)}</span>
            <p title={card.summary ?? undefined}>{card.summary}</p>
          </li>
        ))}
      </ul>
    </section>
  );
}
