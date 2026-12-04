import { useId, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../shared/i18n/messages";
import {
  kinds,
  listCatalogCategories,
  loaders,
  sorts,
} from "../shared/ipc/catalog";
import type { CategoryOption, Filters, Source } from "../shared/ipc/catalog";

export const kindLabels = {
  mod: "catalogKindMod",
  resource_pack: "catalogKindResource",
  shader_pack: "catalogKindShader",
  data_pack: "catalogKindData",
  world: "catalogKindWorld",
  modpack: "catalogKindModpack",
} as const;
const loaderLabels = {
  fabric: "Fabric",
  forge: "Forge",
  neo_forge: "NeoForge",
  quilt: "Quilt",
} as const;
const sortLabels = {
  relevance: "catalogSortRelevance",
  popularity: "catalogSortPopularity",
  downloads: "catalogSortDownloads",
  recently_updated: "catalogSortUpdated",
  newest: "catalogSortNewest",
  title: "catalogSortTitle",
} as const;

export function sourceName(source: Source, t: (key: TranslationKey) => string) {
  return source === "local"
    ? t("catalogLocal")
    : source === "modrinth"
      ? "Modrinth"
      : "CurseForge";
}

export function CatalogFilters({
  filters,
  onChange,
  selected,
}: {
  filters: Filters;
  onChange: (filters: Filters) => void;
  selected: Source[];
}) {
  const t = useTranslate();
  const id = useId();
  const request = useRef(0);
  const [taxonomy, setTaxonomy] = useState<{
    source: Source;
    options?: CategoryOption[];
    error?: boolean;
  }>();
  const categorySource = taxonomy?.source ?? "";
  const categorySources = selected.filter((source) => source !== "local");
  const optionSource =
    categorySources.find((source) => source === categorySource) ?? "";
  const options = optionSource ? taxonomy?.options : undefined;
  const picked = filters.categories?.ids ?? [];

  function fetchCategories(source: Source) {
    const generation = ++request.current;
    setTaxonomy({ source });
    void listCatalogCategories(source).then(
      (options) => {
        if (request.current === generation) setTaxonomy({ source, options });
      },
      () => {
        if (request.current === generation)
          setTaxonomy({ source, error: true });
      },
    );
  }

  function reset() {
    request.current++;
    setTaxonomy(undefined);
    onChange({});
  }

  const loaderAllowed =
    !filters.kind || filters.kind === "mod" || filters.kind === "modpack";
  const needsVersion = Boolean(
    filters.loader && !filters.gameVersion && selected.includes("curseforge"),
  );

  return (
    <fieldset className="catalog-filters">
      <legend>{t("catalogFilters")}</legend>
      <div className="catalog-filter-grid">
        <label>
          {t("catalogKind")}
          <select
            value={filters.kind ?? ""}
            onChange={(event) => {
              const kind = kinds.find(
                (option) => option === event.target.value,
              );
              onChange({
                ...filters,
                kind,
                loader:
                  !kind || kind === "mod" || kind === "modpack"
                    ? filters.loader
                    : undefined,
              });
            }}
          >
            <option value="">{t("catalogAny")}</option>
            {kinds.map((kind) => (
              <option key={kind} value={kind}>
                {t(kindLabels[kind])}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("catalogGameVersion")}
          <input
            value={filters.gameVersion ?? ""}
            maxLength={32}
            placeholder="1.21.1"
            onChange={(event) =>
              onChange({
                ...filters,
                gameVersion: event.target.value || undefined,
              })
            }
          />
        </label>
        <label>
          {t("catalogLoader")}
          <select
            value={filters.loader ?? ""}
            disabled={!loaderAllowed}
            onChange={(event) =>
              onChange({
                ...filters,
                loader: loaders.find((option) => option === event.target.value),
              })
            }
          >
            <option value="">{t("catalogAny")}</option>
            {loaders.map((loader) => (
              <option key={loader} value={loader}>
                {loaderLabels[loader]}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("catalogEnvironment")}
          <select
            value={filters.environment ?? ""}
            onChange={(event) => {
              const value = event.target.value;
              onChange({
                ...filters,
                environment:
                  value === "client" || value === "server" ? value : undefined,
              });
            }}
          >
            <option value="">{t("catalogAny")}</option>
            <option value="client">{t("catalogClient")}</option>
            <option value="server">{t("catalogServer")}</option>
          </select>
        </label>
        <label>
          {t("catalogLicense")}
          <input
            value={filters.license ?? ""}
            maxLength={64}
            placeholder="MIT"
            onChange={(event) =>
              onChange({ ...filters, license: event.target.value || undefined })
            }
          />
        </label>
        <label>
          {t("catalogReleaseChannel")}
          <select
            value={filters.releaseChannel ?? ""}
            onChange={(event) => {
              const value = event.target.value;
              onChange({
                ...filters,
                releaseChannel:
                  value === "release" || value === "beta" || value === "alpha"
                    ? value
                    : undefined,
              });
            }}
          >
            <option value="">{t("catalogAny")}</option>
            <option value="release">{t("catalogRelease")}</option>
            <option value="beta">{t("catalogBeta")}</option>
            <option value="alpha">{t("catalogAlpha")}</option>
          </select>
        </label>
        <label>
          {t("catalogSort")}
          <select
            value={filters.sort ?? "relevance"}
            onChange={(event) =>
              onChange({
                ...filters,
                sort: sorts.find((option) => option === event.target.value),
              })
            }
          >
            {sorts.map((sort) => (
              <option key={sort} value={sort}>
                {t(sortLabels[sort])}
              </option>
            ))}
          </select>
        </label>
      </div>
      {needsVersion && <p role="status">{t("catalogCurseForgeVersion")}</p>}
      {filters.releaseChannel && <p>{t("catalogReleaseScope")}</p>}
      <p>
        {t(filters.sort === "title" ? "catalogTitleScope" : "catalogSortScope")}
      </p>
      <div className="catalog-filter-grid">
        <label>
          {t("catalogCategorySource")}
          <select
            value={optionSource}
            onChange={(event) => {
              const source = categorySources.find(
                (entry) => entry === event.target.value,
              );
              onChange({ ...filters, categories: undefined });
              if (source) fetchCategories(source);
              else {
                request.current++;
                setTaxonomy(undefined);
              }
            }}
          >
            <option value="">{t("catalogAny")}</option>
            {categorySources.map((source) => (
              <option key={source} value={source}>
                {sourceName(source, t)}
              </option>
            ))}
          </select>
        </label>
        {optionSource && (
          <label>
            {t("catalogCategoryMode")}
            <select
              value={filters.categories?.mode ?? "all"}
              disabled={picked.length === 0 || optionSource === "curseforge"}
              onChange={(event) =>
                onChange({
                  ...filters,
                  categories: {
                    mode: event.target.value === "any" ? "any" : "all",
                    ids: picked,
                  },
                })
              }
            >
              <option value="all">{t("catalogCategoryAll")}</option>
              <option value="any">{t("catalogCategoryAny")}</option>
            </select>
          </label>
        )}
      </div>
      {optionSource && (
        <div className="catalog-taxonomy">
          {options ? (
            <label>
              {t("catalogCategories")}
              <select
                multiple={optionSource === "modrinth"}
                size={optionSource === "modrinth" ? 5 : 1}
                aria-describedby={id}
                value={
                  optionSource === "modrinth"
                    ? picked.map((entry) => String(entry.id))
                    : String(picked[0]?.id ?? "")
                }
                onChange={(event) => {
                  const ids = Array.from(event.target.selectedOptions)
                    .flatMap((option) => {
                      const match = options.find(
                        (entry) => String(entry.id.id) === option.value,
                      );
                      return match ? [match.id] : [];
                    })
                    .slice(0, 8);
                  onChange({
                    ...filters,
                    categories: ids.length
                      ? { mode: filters.categories?.mode ?? "all", ids }
                      : undefined,
                  });
                }}
              >
                {optionSource === "curseforge" && (
                  <option value="">{t("catalogAny")}</option>
                )}
                {options.map(({ id, name }) => (
                  <option key={id.id} value={id.id}>
                    {name}
                  </option>
                ))}
              </select>
            </label>
          ) : (
            <p role="status">
              {t(taxonomy?.error ? "catalogCategoriesError" : "catalogLoading")}
            </p>
          )}
          <p id={id}>
            {t(
              optionSource === "modrinth"
                ? "catalogMultiCategoryHint"
                : "catalogSingleCategoryHint",
            )}
          </p>
          {taxonomy?.error && taxonomy.source === optionSource && (
            <button
              type="button"
              onClick={() => fetchCategories(taxonomy.source)}
            >
              {t("retry")}
            </button>
          )}
          {picked.length > 0 && (
            <button
              type="button"
              onClick={() => onChange({ ...filters, categories: undefined })}
            >
              {t("catalogClearCategories")}
            </button>
          )}
        </div>
      )}
      <button type="button" onClick={reset}>
        {t("catalogReset")}
      </button>
    </fieldset>
  );
}
