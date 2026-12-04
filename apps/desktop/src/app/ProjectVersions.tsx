import { useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import { loaders, sourceIdKey } from "../shared/ipc/catalog";
import type { ProjectVersion } from "../shared/ipc/project";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { ProjectDescription, ProjectLink } from "./ProjectDescription";
import {
  useProjectFiles,
  useProjectVersions,
  visibleVersions,
} from "./project-view";

const releaseChannels = ["release", "beta", "alpha"] as const;
const loaderNames = {
  fabric: "Fabric",
  forge: "Forge",
  neo_forge: "NeoForge",
  quilt: "Quilt",
} as const;
const policyLabels = {
  direct: "projectDirect",
  manual: "projectManual",
  blocked: "projectBlocked",
  unknown: "projectUnknownAccess",
} as const;

export function ProjectVersions({ view }: { view: string }) {
  const t = useTranslate();
  const {
    result,
    retry,
    data: accumulated,
    moreError,
    loadingMore,
    loadMore,
  } = useProjectVersions(view);
  const [game, setGame] = useState("");
  const [loader, setLoader] = useState("");
  const [channel, setChannel] = useState("");
  const [selected, setSelected] = useState<ProjectVersion>();
  if (result === null) return <LoadingState label={t("projectLoading")} />;
  if (!result.ok) return <ErrorState error={result.error} onRetry={retry} />;
  const data = accumulated ?? result.data;
  const versions = visibleVersions(data.versions, { game, loader, channel });

  return (
    <>
      <div className="project-fields">
        <label>
          {t("catalogGameVersion")}
          <input
            value={game}
            maxLength={32}
            onChange={(event) => setGame(event.target.value)}
          />
        </label>
        <label>
          {t("catalogLoader")}
          <select
            value={loader}
            onChange={(event) => setLoader(event.target.value)}
          >
            <option value="">{t("catalogAny")}</option>
            {loaders.map((item) => (
              <option value={item} key={item}>
                {loaderNames[item]}
              </option>
            ))}
          </select>
        </label>
        <label>
          {t("catalogReleaseChannel")}
          <select
            value={channel}
            onChange={(event) => setChannel(event.target.value)}
          >
            <option value="">{t("catalogAny")}</option>
            {releaseChannels.map((item) => (
              <option value={item} key={item}>
                {t(
                  item === "release"
                    ? "catalogRelease"
                    : item === "beta"
                      ? "catalogBeta"
                      : "catalogAlpha",
                )}
              </option>
            ))}
          </select>
        </label>
      </div>
      {versions.length ? (
        <label className="project-version-picker">
          {t("projectChooseVersion")}
          <select
            value={
              selected && versions.includes(selected)
                ? sourceIdKey(selected.id)
                : ""
            }
            onChange={(event) => {
              const next = versions.find(
                (version) => sourceIdKey(version.id) === event.target.value,
              );
              if (next) setSelected(next);
            }}
          >
            <option value="" disabled>
              {t("projectChooseVersion")}
            </option>
            {versions.map((version) => (
              <option
                value={sourceIdKey(version.id)}
                key={sourceIdKey(version.id)}
              >
                {version.name ?? version.number ?? String(version.id.id)}
              </option>
            ))}
          </select>
        </label>
      ) : (
        <p>{t("projectNoVersions")}</p>
      )}
      {data.next !== null && (
        <button
          type="button"
          disabled={loadingMore}
          onClick={() => void loadMore()}
        >
          {t("catalogMore")}
        </button>
      )}
      {moreError && (
        <ErrorState error={moreError} onRetry={() => void loadMore()} />
      )}
      {selected && (
        <VersionFiles
          key={sourceIdKey(selected.id)}
          view={view}
          version={selected}
        />
      )}
    </>
  );
}

function VersionFiles({
  view,
  version,
}: {
  view: string;
  version: ProjectVersion;
}) {
  const t = useTranslate();
  const { result, retry } = useProjectFiles(view, version.id);
  const [selected, setSelected] = useState<string>();
  const date =
    version.published_at_unix_ms === null
      ? undefined
      : new Date(version.published_at_unix_ms);
  const file = result?.ok
    ? result.data.files.find((entry) => entry.id.external_file === selected)
    : undefined;
  return (
    <section className="project-version-details">
      <h3>{version.name ?? version.number ?? String(version.id.id)}</h3>
      {date && !Number.isNaN(date.valueOf()) && (
        <time dateTime={date.toISOString()}>
          {date.toLocaleDateString(document.documentElement.lang)}
        </time>
      )}
      <p>
        {version.game_versions?.join(", ")}{" "}
        {version.loaders
          ?.filter((loader) => typeof loader === "string")
          .map(
            (loader) =>
              loaderNames[loader as keyof typeof loaderNames] ?? loader,
          )
          .join(", ")}
      </p>
      {result === null ? (
        <LoadingState label={t("projectLoading")} />
      ) : result.ok ? (
        result.data.files.length ? (
          <fieldset>
            <legend>{t("projectFiles")}</legend>
            {result.data.files.map((entry) => (
              <label
                key={entry.id.external_file}
                className="project-file-option"
              >
                <input
                  type="radio"
                  name="project-file"
                  value={entry.id.external_file}
                  checked={selected === entry.id.external_file}
                  onChange={() => setSelected(entry.id.external_file)}
                />
                <span>{entry.filename}</span>
              </label>
            ))}
          </fieldset>
        ) : (
          <p>{t("projectNoFiles")}</p>
        )
      ) : (
        <ErrorState error={result.error} onRetry={retry} />
      )}
      {file && (
        <dl className="project-file-info">
          <div>
            <dt>{t("projectFileId")}</dt>
            <dd>
              <code>
                {file.id.version.source}/{file.id.version.id}/
                {file.id.external_file}
              </code>
            </dd>
          </div>
          {file.size_bytes !== null && (
            <div>
              <dt>{t("projectFileSize")}</dt>
              <dd>
                {file.size_bytes.toLocaleString(document.documentElement.lang)}
              </dd>
            </div>
          )}
          <div>
            <dt>{t("projectAccess")}</dt>
            <dd>{t(policyLabels[file.policy])}</dd>
          </div>
          {file.hashes.map((hash) => (
            <div key={hash.digest}>
              <dt>
                {typeof hash.algorithm === "string"
                  ? hash.algorithm.toUpperCase()
                  : hash.algorithm.other}
              </dt>
              <dd>
                <code>{hash.digest}</code>
              </dd>
            </div>
          ))}
          {file.manual_url && (
            <div>
              <dt>{t("projectWebsite")}</dt>
              <dd>
                <ProjectLink url={file.manual_url}>
                  {t("projectWebsite")}
                </ProjectLink>
              </dd>
            </div>
          )}
        </dl>
      )}
      {result?.ok && result.data.changelog && (
        <section>
          <h4>{t("projectChangelog")}</h4>
          <ProjectDescription text={result.data.changelog} />
        </section>
      )}
    </section>
  );
}
