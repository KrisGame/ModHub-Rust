import type { Profile } from "../shared/ipc/profiles";
import { metadataHint } from "./CatalogTarget";
import { useLayoutEffect, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { Card, Source } from "../shared/ipc/catalog";
import type {
  ProjectImage,
  ProjectMember,
  ProjectVersion,
} from "../shared/ipc/project";
import { Tabs } from "../shared/ui/Spatial";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { kindLabels, sourceName } from "./CatalogFilters";
import { sourceIdKey } from "../shared/ipc/catalog";
import type { CatalogCard } from "./catalog-layout";
import { ProjectDescription, ProjectLink } from "./ProjectDescription";
import {
  RelationshipList,
  ReverseRelationshipList,
} from "./ProjectRelationships";
import { ProjectVersions } from "./ProjectVersions";
import { useProjectSource, useProjectSupplement } from "./project-view";
import type { DraftSelection } from "./draft-preview";

const linkLabels = {
  website: "projectWebsite",
  source: "projectCode",
  issues: "projectIssues",
  wiki: "projectWiki",
  license: "projectLicense",
  discord: "projectDiscord",
} as const;

export default function ProjectPage({
  card,
  onBack,
  initialVersions = false,
  target,
  initialKey,
  onAddToDraft,
  draftProjectKeys,
}: {
  card: CatalogCard;
  onBack: () => void;
  initialVersions?: boolean;
  target?: Profile;
  initialKey?: string;
  onAddToDraft?: (item: DraftSelection) => void;
  draftProjectKeys?: ReadonlySet<string>;
}) {
  const t = useTranslate();
  const [selection, setSelection] = useState({
    source:
      card.listings?.find((item) => sourceIdKey(item.id) === initialKey)?.id
        .source ?? card.id.source,
    activation: 0,
  });
  const listings = card.listings ?? [card];
  const active =
    listings.find((listing) => listing.id.source === selection.source) ?? card;
  const ref = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    ref.current?.focus({ preventScroll: true });
    const panel = ref.current?.closest("dialog");
    if (panel) panel.scrollTop = 0;
    else window.scrollTo({ top: 0, behavior: "instant" });
  }, []);
  return (
    <section className="project-page" aria-labelledby="selected-project-title">
      <div className="inspector-heading">
        <ProjectImagePreview
          key={active.iconUrl}
          url={active.iconUrl}
          className="project-icon"
        />
        <h2 id="selected-project-title" tabIndex={-1} ref={ref}>
          {active.title}
        </h2>
      </div>
      <div
        className="project-actions"
        role="group"
        aria-label={t("catalogSources")}
      >
        {listings.map((listing) => (
          <button
            type="button"
            key={sourceIdKey(listing.id)}
            aria-pressed={active.id.source === listing.id.source}
            onClick={() =>
              setSelection((previous) =>
                previous.source === listing.id.source
                  ? previous
                  : {
                      source: listing.id.source,
                      activation: previous.activation + 1,
                    },
              )
            }
          >
            {sourceName(listing.id.source, t)}
          </button>
        ))}
      </div>
      {target && (
        <small>
          {target.name} · {t(metadataHint(active, target))} ·{" "}
          {t(
            target.loader === "vanilla"
              ? "discoveryVanilla"
              : "discoveryMetadata",
          )}
        </small>
      )}
      {listings.map((listing) => (
        <div key={sourceIdKey(listing.id)} hidden={listing !== active}>
          <SourceProject
            listing={listing}
            initialVersions={initialVersions}
            target={target}
            activation={listing === active ? selection.activation : null}
            onAddToDraft={onAddToDraft}
            inDraft={draftProjectKeys?.has(sourceIdKey(listing.id)) ?? false}
          />
        </div>
      ))}
      <button type="button" onClick={onBack}>
        {t("projectBack")}
      </button>
    </section>
  );
}

export function SourceProject({
  listing,
  activation = 0,
  initialVersions = false,
  target,
  onAddToDraft,
  inDraft = false,
}: {
  listing: Card;
  activation?: number | null;
  initialVersions?: boolean;
  target?: Profile;
  onAddToDraft?: (item: DraftSelection) => void;
  inDraft?: boolean;
}) {
  const t = useTranslate();
  const [tab, setTab] = useState<"overview" | "versions" | "gallery">(
    initialVersions ? "versions" : "overview",
  );
  const [visitedVersions, setVisitedVersions] = useState(initialVersions);
  const [filters, setFilters] = useState({
    game: target?.game_version ?? "",
    loader:
      target &&
      target.loader !== "vanilla" &&
      (listing.kind === "mod" || listing.kind === "modpack")
        ? target.loader
        : "",
    channel: "",
  });
  const [version, setVersion] = useState<ProjectVersion>();
  const [file, setFile] = useState<string>();
  const lastOffset = useRef(0);
  const [image, selectImage] = useState<string>();
  const { result, retry } = useProjectSource(listing.id, activation);
  const detail = result?.ok ? result.data : undefined;
  const project = detail?.project ?? listing;
  const icon = detail?.project.icon_url ?? listing.iconUrl;
  return (
    <>
      <div className="project-header">
        {!listing.iconUrl && icon && (
          <ProjectImagePreview key={icon} url={icon} className="project-icon" />
        )}
        <div>
          <p>
            {[
              project.author ?? listing.author,
              project.kind && t(kindLabels[project.kind]),
            ]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </div>
      </div>
      {result === null ? (
        <LoadingState label={t("projectLoading")} />
      ) : result.ok ? (
        <Tabs
          label={t("projectSections")}
          active={tab}
          onChange={(next) => {
            if (next === "versions") setVisitedVersions(true);
            setTab(next);
          }}
          items={[
            {
              value: "overview",
              label: t("projectOverview"),
              panel: (
                <ProjectOverview
                  key={result.data.view}
                  detail={result.data}
                  source={listing.id.source}
                />
              ),
            },
            {
              value: "versions",
              label: t("projectVersions"),
              panel: visitedVersions ? (
                <ProjectVersions
                  key={result.data.view}
                  view={result.data.view}
                  lastOffset={lastOffset}
                  filters={filters}
                  setFilters={setFilters}
                  selected={version}
                  selectVersion={(value) => {
                    setVersion(value);
                    setFile(undefined);
                  }}
                  selectedFile={file}
                  selectFile={setFile}
                  inDraft={inDraft}
                  onAddToDraft={
                    onAddToDraft
                      ? ({ version: selectedVersion, file: selectedFileObj }) =>
                          onAddToDraft({
                            project: listing.id,
                            version: selectedVersion.id,
                            file: selectedFileObj ? selectedFileObj.id : null,
                            kind: project.kind ?? null,
                            title: project.title,
                            versionLabel:
                              selectedVersion.name ??
                              selectedVersion.number ??
                              String(selectedVersion.id.id),
                            filename: selectedFileObj?.filename ?? null,
                          })
                      : undefined
                  }
                />
              ) : null,
            },
            {
              value: "gallery",
              label: t("projectGallery"),
              panel: (
                <Gallery
                  images={result.data.gallery}
                  selection={image}
                  selectImage={selectImage}
                />
              ),
            },
          ]}
        />
      ) : (
        <ErrorState error={result.error} onRetry={retry} />
      )}
    </>
  );
}

function ProjectOverview({
  detail,
  source,
}: {
  detail: Extract<
    NonNullable<ReturnType<typeof useProjectSource>["result"]>,
    { ok: true }
  >["data"];
  source: Source;
}) {
  const t = useTranslate();
  const { result, retry } = useProjectSupplement(detail.view);
  const html = source === "curseforge";
  const members: ProjectMember[] =
    result?.ok && !html ? result.data.members : detail.members;
  const description =
    html && result?.ok ? result.data.description : detail.description;
  const suggestions =
    html && result?.ok ? result.data.suggestions : detail.suggestions;
  const fields = [
    [
      t("projectLicense"),
      detail.license ??
        (html ? t("projectApiUnavailable") : t("projectMissing")),
    ],
    [t("catalogCategories"), detail.categories?.join(", ")],
    [t("catalogGameVersion"), detail.game_versions?.join(", ")],
    [
      t("catalogLoader"),
      detail.loaders
        ?.map((loader) => (typeof loader === "string" ? loader : loader.other))
        .join(", "),
    ],
    [
      t("projectDownloads"),
      detail.downloads?.toLocaleString(document.documentElement.lang),
    ],
    [t("projectClient"), detail.client_side],
    [t("projectServer"), detail.server_side],
  ];
  return (
    <>
      <h3>{t("projectOverview")}</h3>
      {detail.project.summary && <p>{detail.project.summary}</p>}
      {html && result === null ? (
        <LoadingState label={t("projectLoading")} />
      ) : html && result && !result.ok ? (
        <ErrorState error={result.error} onRetry={retry} />
      ) : (
        <ProjectDescription text={description} html={html} />
      )}
      {!!suggestions?.length && (
        <section>
          <h3>{t("relationDescription")}</h3>
          <RelationshipList entries={suggestions} />
        </section>
      )}
      <ReverseRelationshipList data={detail.reverse} />
      <h3>{t("projectMembers")}</h3>
      {!html && result === null && <LoadingState label={t("projectLoading")} />}
      {!html && result && !result.ok && (
        <ErrorState error={result.error} onRetry={retry} />
      )}
      {members?.length ? (
        <ul>
          {members.map((member, index) => (
            <li key={index}>
              {member.url ? (
                <ProjectLink url={member.url}>{member.name}</ProjectLink>
              ) : (
                member.name
              )}
              {member.role && <> · {member.role}</>}
            </li>
          ))}
        </ul>
      ) : (
        (html || result?.ok) && <p>{t("projectMissing")}</p>
      )}
      <dl className="project-file-info">
        {fields.map(([label, value]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd>{value || t("projectMissing")}</dd>
          </div>
        ))}
      </dl>
      <div className="project-actions">
        {detail.links.map((link) => (
          <ProjectLink key={link.kind} url={link.url}>
            {t(linkLabels[link.kind])}
          </ProjectLink>
        ))}
      </div>
    </>
  );
}

function ProjectImagePreview({
  url,
  caption = "",
  className,
}: {
  url?: string | null;
  caption?: string;
  className?: string;
}) {
  const [failed, setFailed] = useState(false);
  return url && !failed ? (
    <img
      className={className}
      src={url}
      alt={caption}
      loading="lazy"
      decoding="async"
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  ) : (
    <span className={className} aria-hidden="true">
      ◇
    </span>
  );
}

export function Gallery({
  images,
  selection,
  selectImage,
}: {
  images: ProjectImage[];
  selection: string | undefined;
  selectImage: (url: string | undefined) => void;
}) {
  const t = useTranslate();
  const selected = images.find((image) => image.url === selection);
  if (!images.length) return <p>{t("projectNoGallery")}</p>;
  return (
    <>
      {selected && (
        <figure className="project-gallery-preview">
          <ProjectImagePreview
            key={selected.url}
            url={selected.url}
            caption={selected.caption ?? ""}
          />
          {selected.caption && <figcaption>{selected.caption}</figcaption>}
          <button type="button" onClick={() => selectImage(undefined)}>
            {t("projectCloseImage")}
          </button>
        </figure>
      )}
      <div className="project-gallery">
        {images.map((image, index) => (
          <button
            type="button"
            key={image.url}
            aria-label={image.caption ?? `${t("projectImage")} ${index + 1}`}
            aria-pressed={selected === image}
            onClick={() => selectImage(image.url)}
          >
            <ProjectImagePreview url={image.url} />
          </button>
        ))}
      </div>
    </>
  );
}
