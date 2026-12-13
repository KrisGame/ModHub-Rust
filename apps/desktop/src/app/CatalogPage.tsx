import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useMemo,
  useState,
} from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import { sourceIdKey, kinds, sorts, sources } from "../shared/ipc/catalog";
import type { Filters, Source } from "../shared/ipc/catalog";
import { useCatalogSearch } from "./useCatalogSearch";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { SearchInput } from "../shared/ui/Spatial";
import { pageToRequest } from "./catalog-state";

import {
  CatalogFilters,
  sourceName,
  kindLabels,
  sortLabels,
} from "./CatalogFilters";
import { CatalogResults } from "./CatalogResults";
import { InstallationPreviewPanel } from "./InstallationPreviewPanel";
import { useInstallation } from "./useInstallation";
import { catalogViews } from "./catalog-layout";
import type { CatalogCard, CatalogView } from "./catalog-layout";
import { listProfiles, type Profile } from "../shared/ipc/profiles";
import { targetFilters } from "./CatalogTarget";
import { ProjectInspector } from "./ProjectInspector";
import "./discovery.css";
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
  const { state, canSearch, constrained, loadPage, cancel } = useCatalogSearch(
    query,
    selected,
    filters,
  );
  const [view, setView] = useState<CatalogView>("grid");
  const [opened, setOpened] = useState<string>();
  const [profileEpoch, refreshProfiles] = useState(0);
  useEffect(() => {
    const refresh = () => refreshProfiles((value) => value + 1);
    window.addEventListener("modhub:installation-settled", refresh);
    return () =>
      window.removeEventListener("modhub:installation-settled", refresh);
  }, []);
  const [profiles, setProfiles] = useState<Profile[]>([]);
  const [profilesError, setProfilesError] = useState(false);
  const [target, setTarget] = useState<Profile>();
  const [versions, setVersions] = useState(false);
  const vanilla = target?.loader === "vanilla";
  const installation = useInstallation(target);
  const draftModel = installation.model;
  useEffect(() => {
    if (!visible || installation.busy) return;
    let active = true;
    void listProfiles().then((result) => {
      if (!active) return;
      setProfilesError(!result.ok);
      if (target) {
        const current = result.ok
          ? result.data.find((item) => item.id === target.id)
          : undefined;
        if (
          !current ||
          current.state === "archived" ||
          current.state === "deleting"
        ) {
          setTarget(undefined);

          setFilters((previous) => ({
            ...previous,
            gameVersion: undefined,
            loader: undefined,
          }));

          setOpened(undefined);
        } else if (current.revision !== target.revision) {
          if (
            current.game_version !== target.game_version ||
            current.loader !== target.loader
          ) {
            setFilters((previous) =>
              targetFilters(
                { ...previous, gameVersion: undefined, loader: undefined },
                current,
              ),
            );
          }
          setTarget(current);
          setOpened(undefined);
        }
      }
      if (!result.ok) setProfiles([]);
      else
        setProfiles(
          result.data.filter(
            (p) => p.state !== "deleting" && p.state !== "archived",
          ),
        );
    });
    return () => {
      active = false;
    };
  }, [visible, target, installation.busy, profileEpoch]);
  const draftProjectKeys = useMemo(
    () =>
      new Set(
        draftModel.draft.selections.map((item) => sourceIdKey(item.project)),
      ),
    [draftModel.draft.selections],
  );
  const savedScroll = useRef<number>(undefined);
  const focusOnReturn = useRef<{ key: string; versions: boolean }>(undefined);
  const project =
    opened &&
    state?.cards.find((card) =>
      (card.listings ?? [card]).some(
        (listing) => sourceIdKey(listing.id) === opened,
      ),
    );

  const openProject = useCallback(
    (card: CatalogCard, trigger: HTMLButtonElement, showVersions = false) => {
      setVersions(showVersions);
      savedScroll.current ??= window.scrollY;
      focusOnReturn.current = {
        key:
          trigger.closest<HTMLElement>("[data-project-key]")?.dataset
            .projectKey ?? sourceIdKey(card.id),
        versions: showVersions,
      };
      setOpened(sourceIdKey(card.id));
    },
    [],
  );

  useLayoutEffect(() => {
    if (project || !visible || savedScroll.current === undefined) return;
    const previous = focusOnReturn.current;
    window.scrollTo({ top: savedScroll.current, behavior: "instant" });
    // A wide grid can remount the trigger when its column count changes back.
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => {
        const viewport =
          document.querySelector<HTMLElement>(".catalog-viewport");
        const trigger =
          previous &&
          viewport?.querySelector<HTMLElement>(
            `[data-project-key="${CSS.escape(previous.key)}"] ${previous.versions ? ".discovery-add" : ".catalog-project-trigger"}`,
          );
        (trigger ?? viewport)?.focus({ preventScroll: true });
        savedScroll.current = undefined;
        focusOnReturn.current = undefined;
      });
    });
    return () => cancelAnimationFrame(frame);
  }, [project, visible]);
  function changeFilters(next: Filters) {
    invalidate();
    setFilters(targetFilters(next, target));
  }
  function invalidate() {
    setOpened(undefined);
    savedScroll.current = undefined;
    focusOnReturn.current = undefined;
    cancel();
  }

  const catalog = (
    <section className="catalog">
      <div className="discovery-tools ui-glass">
        <div className="discovery-row">
          <label className="discovery-sr" htmlFor="catalog-query">
            {t("catalogQuery")}
          </label>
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
          <select
            title={
              target
                ? `${target.name} · ${target.game_version} · ${target.loader}`
                : t("discoveryFree")
            }
            disabled={installation.busy}
            aria-label={t("discoveryTarget")}
            value={target?.id ?? ""}
            onChange={(event) => {
              const profile = profiles.find((p) => p.id === event.target.value);
              invalidate();
              setTarget(profile);
              setFilters(
                targetFilters(
                  { ...filters, gameVersion: undefined, loader: undefined },
                  profile,
                ),
              );
            }}
          >
            <option value="">{t("discoveryFree")}</option>
            {profiles.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name} · {p.game_version} · {p.loader}
              </option>
            ))}
          </select>
          <select
            title={t(sortLabels[filters.sort ?? "relevance"])}
            aria-label={t("catalogSort")}
            value={filters.sort ?? "relevance"}
            onChange={(event) =>
              changeFilters({
                ...filters,
                sort: sorts.find((sort) => sort === event.target.value),
              })
            }
          >
            {sorts.map((sort) => (
              <option key={sort} value={sort}>
                {t(sortLabels[sort])}
              </option>
            ))}
          </select>
          <label className="catalog-view-picker">
            <select
              aria-label={t("catalogView")}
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
        </div>
        {profilesError && (
          <span role="alert">{t("discoveryProfilesError")}</span>
        )}
        {target && (
          <small>{t(vanilla ? "discoveryVanilla" : "discoveryMetadata")}</small>
        )}
        <div
          className="discovery-kinds"
          role="group"
          aria-label={t("catalogKind")}
        >
          {kinds.map((kind) => (
            <button
              key={kind}
              aria-pressed={filters.kind === kind}
              onClick={() =>
                changeFilters({
                  ...filters,
                  kind: filters.kind === kind ? undefined : kind,
                  loader:
                    kind === "mod" || kind === "modpack"
                      ? filters.loader
                      : undefined,
                })
              }
            >
              {t(kindLabels[kind])}
            </button>
          ))}
        </div>
        <div className="discovery-options">
          <fieldset className="catalog-sources">
            <legend className="discovery-sr">{t("catalogSources")}</legend>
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
        </div>
        <details className="discovery-advanced">
          <summary>
            {t("discoveryAdvanced")} ·{" "}
            {Object.values(filters).filter(Boolean).length}
          </summary>
          <CatalogFilters
            locked={!!target}
            filters={filters}
            selected={selected}
            onChange={changeFilters}
          />
        </details>
      </div>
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
      {!canSearch && selected.length > 0 && (
        <div className="discovery-welcome">
          <strong>{t("discoveryExplore")}</strong>
          <p>{t("discoveryExploreHint")}</p>
        </div>
      )}
      <CatalogResults
        key={state?.id}
        cards={state?.cards ?? emptyCards}
        view={view}
        visible={visible}
        active={opened}
        draftKeys={draftProjectKeys}
        target={target}
        onOpen={openProject}
      />
    </section>
  );
  return (
    <>
      {installation.ready && (
        <InstallationPreviewPanel model={draftModel} workspace={installation} />
      )}
      {installation.failed && (
        <p role="alert">
          {t("discoverySaveError")}{" "}
          <button onClick={installation.reload}>{t("workspaceReload")}</button>
        </p>
      )}
      <div className="discovery" data-open={!!project}>
        {catalog}
        {visible && project && (
          <ProjectInspector onClose={() => setOpened(undefined)}>
            <Suspense fallback={<LoadingState label={t("projectLoading")} />}>
              <ProjectPage
                key={opened + "-" + versions}
                initialVersions={versions}
                target={target}
                initialKey={opened}
                card={project}
                onBack={() => setOpened(undefined)}
                onAddToDraft={
                  !installation.ready ||
                  installation.busy ||
                  installation.failed
                    ? undefined
                    : draftModel.addSelection
                }
                draftProjectKeys={draftProjectKeys}
              />
            </Suspense>
          </ProjectInspector>
        )}
      </div>
    </>
  );
}
