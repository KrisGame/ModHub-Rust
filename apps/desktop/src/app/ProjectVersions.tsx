import { useTranslate } from "../shared/i18n/LocaleProvider";
import { loaders, sourceIdKey } from "../shared/ipc/catalog";
import type {
  DeclaredDependency,
  ProjectFile,
  ProjectVersion,
} from "../shared/ipc/project";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { ProjectDescription, ProjectLink } from "./ProjectDescription";
import { RelationshipList } from "./ProjectRelationships";
import {
  useProjectFiles,
  useProjectVersions,
  useVersionSupplement,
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

export function ProjectVersions({
  view,
  lastOffset,
  filters,
  setFilters,
  selected,
  selectVersion,
  selectedFile,
  selectFile,
  onAddToDraft,
  inDraft,
}: {
  view: string;
  lastOffset: { current: number };
  filters: { game: string; loader: string; channel: string };
  setFilters: (value: {
    game: string;
    loader: string;
    channel: string;
  }) => void;
  selected: ProjectVersion | undefined;
  selectVersion: (version: ProjectVersion) => void;
  selectedFile: string | undefined;
  selectFile: (value: string) => void;
  onAddToDraft?: (payload: {
    version: ProjectVersion;
    file: ProjectFile | undefined;
  }) => void;
  inDraft?: boolean;
}) {
  const t = useTranslate();
  const {
    result,
    retry,
    data: accumulated,
    moreError,
    loadingMore,
    loadMore,
  } = useProjectVersions(view, lastOffset);
  const { game, loader, channel } = filters;
  if (result === null) return <LoadingState label={t("projectLoading")} />;
  if (!result.ok) return <ErrorState error={result.error} onRetry={retry} />;
  const data = accumulated ?? result.data;
  const versions = visibleVersions(data.versions, filters);
  const current =
    selected &&
    data.versions.find(
      (entry) => sourceIdKey(entry.id) === sourceIdKey(selected.id),
    );

  return (
    <>
      <div className="project-fields">
        <label>
          {t("catalogGameVersion")}
          <input
            value={game}
            maxLength={32}
            onChange={(event) =>
              setFilters({ ...filters, game: event.target.value })
            }
          />
        </label>
        <label>
          {t("catalogLoader")}
          <select
            value={loader}
            onChange={(event) =>
              setFilters({ ...filters, loader: event.target.value })
            }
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
            onChange={(event) =>
              setFilters({ ...filters, channel: event.target.value })
            }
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
              current && versions.includes(current)
                ? sourceIdKey(current.id)
                : ""
            }
            onChange={(event) => {
              const next = versions.find(
                (version) => sourceIdKey(version.id) === event.target.value,
              );
              if (next) selectVersion(next);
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
      {current && (
        <VersionFiles
          key={sourceIdKey(current.id)}
          view={view}
          version={current}
          selected={selectedFile}
          setSelected={selectFile}
          onAddToDraft={onAddToDraft}
          inDraft={inDraft}
        />
      )}
    </>
  );
}

function VersionFiles({
  view,
  version,
  selected,
  setSelected,
  onAddToDraft,
  inDraft,
}: {
  view: string;
  version: ProjectVersion;
  selected: string | undefined;
  setSelected: (id: string) => void;
  onAddToDraft?: (payload: {
    version: ProjectVersion;
    file: ProjectFile | undefined;
  }) => void;
  inDraft?: boolean;
}) {
  const t = useTranslate();
  const { result, retry } = useProjectFiles(view, version.id);
  const date =
    version.published_at_unix_ms === null
      ? undefined
      : new Date(version.published_at_unix_ms);
  const file = result?.ok
    ? result.data.files.find((entry) => entry.id.external_file === selected)
    : undefined;
  return (
    <section className="project-version-details">
      <div className="project-version-header">
        <h3>{version.name ?? version.number ?? String(version.id.id)}</h3>
        {onAddToDraft && (
          <button
            type="button"
            disabled={!file}
            onClick={() => onAddToDraft({ version, file })}
          >
            {t(inDraft ? "previewInDraft" : "previewAddToDraft")}
          </button>
        )}
      </div>
      {date && !Number.isNaN(date.valueOf()) && (
        <time dateTime={date.toISOString()}>
          {date.toLocaleDateString(document.documentElement.lang)}
        </time>
      )}
      <p>
        {t("catalogReleaseChannel")} ·{" "}
        {version.channel === "release"
          ? t("catalogRelease")
          : version.channel === "beta"
            ? t("catalogBeta")
            : version.channel === "alpha"
              ? t("catalogAlpha")
              : (version.channel?.other ?? t("projectMissing"))}
      </p>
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
      <VersionSupplement action="changelog" view={view} version={version} />
      <VersionSupplement action="dependencies" view={view} version={version} />
    </section>
  );
}

export function VersionSupplement({
  action,
  view,
  version,
}: {
  action: "changelog" | "dependencies";
  view: string;
  version: ProjectVersion;
}) {
  const t = useTranslate();
  const { result, retry } = useVersionSupplement(action, view, version.id);
  return (
    <section>
      <h4>
        {t(action === "changelog" ? "projectChangelog" : "projectDependencies")}
      </h4>
      {result === null ? (
        <LoadingState label={t("projectLoading")} />
      ) : !result.ok ? (
        <ErrorState error={result.error} onRetry={retry} />
      ) : "text" in result.data ? (
        result.data.text ? (
          <ProjectDescription
            text={result.data.text}
            html={version.id.source === "curseforge"}
          />
        ) : (
          <p>{t("projectMissing")}</p>
        )
      ) : (
        <>
          {result.data.assessments?.length ? (
            <RelationshipList entries={result.data.assessments} />
          ) : (
            <DeclaredDependencies entries={result.data.entries} />
          )}
          {result.data.truncated && <p>{t("relationTruncated")}</p>}
        </>
      )}
    </section>
  );
}

const dependencyLabels = {
  required: "projectRequired",
  optional: "projectOptional",
  incompatible: "projectIncompatible",
  embedded: "projectEmbedded",
} as const;

function DeclaredDependencies({ entries }: { entries: DeclaredDependency[] }) {
  const t = useTranslate();
  return (
    <>
      {entries.length ? (
        <ul>
          {entries.map((entry, index) => (
            <li key={index}>
              {typeof entry.kind === "string"
                ? t(dependencyLabels[entry.kind])
                : entry.kind.other}
              {entry.target_project && (
                <>
                  {" "}
                  · {t("projectTarget")}{" "}
                  <code>{sourceIdKey(entry.target_project)}</code>
                </>
              )}
              {entry.target_version && (
                <>
                  {" "}
                  · {t("projectVersions")}{" "}
                  <code>{sourceIdKey(entry.target_version)}</code>
                </>
              )}
              {entry.filename && <> · {entry.filename}</>}
            </li>
          ))}
        </ul>
      ) : (
        <p>{t("projectNoDependencies")}</p>
      )}
    </>
  );
}
