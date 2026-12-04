import { useLayoutEffect, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { Card, Source } from "../shared/ipc/catalog";
import type { ProjectImage } from "../shared/ipc/project";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { kindLabels, sourceName } from "./CatalogFilters";
import { sourceIdKey } from "../shared/ipc/catalog";
import type { CatalogCard } from "./catalog-layout";
import { ProjectDescription, ProjectLink } from "./ProjectDescription";
import { ProjectVersions } from "./ProjectVersions";
import { useProjectSource } from "./project-view";

const linkLabels = {
  website: "projectWebsite",
  source: "projectCode",
  issues: "projectIssues",
  wiki: "projectWiki",
} as const;

export default function ProjectPage({
  card,
  onBack,
}: {
  card: CatalogCard;
  onBack: () => void;
}) {
  const t = useTranslate();
  const [selected, setSelected] = useState<Source>(card.id.source);
  const listings = card.listings ?? [card];
  const active =
    listings.find((listing) => listing.id.source === selected) ?? card;
  const ref = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    ref.current?.focus({ preventScroll: true });
    window.scrollTo({ top: 0, behavior: "instant" });
  }, []);
  return (
    <section className="project-page" aria-labelledby="selected-project-title">
      <button type="button" onClick={onBack}>
        {t("projectBack")}
      </button>
      <h2 id="selected-project-title" tabIndex={-1} ref={ref}>
        {active.title}
      </h2>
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
            onClick={() => setSelected(listing.id.source)}
          >
            {sourceName(listing.id.source, t)}
          </button>
        ))}
      </div>
      <SourceProject key={sourceIdKey(active.id)} listing={active} />
    </section>
  );
}

export function SourceProject({ listing }: { listing: Card }) {
  const t = useTranslate();
  const [tab, setTab] = useState<"overview" | "versions" | "gallery">(
    "overview",
  );
  const [visitedVersions, setVisitedVersions] = useState(false);
  const { result, retry } = useProjectSource(listing.id);
  const detail = result?.ok ? result.data : undefined;
  const project = detail?.project ?? listing;
  const icon = detail?.project.icon_url ?? listing.iconUrl;
  return (
    <>
      <div className="project-header">
        <ProjectImagePreview key={icon} url={icon} className="project-icon" />
        <div>
          <p>
            {[project.author, project.kind && t(kindLabels[project.kind])]
              .filter(Boolean)
              .join(" · ")}
          </p>
        </div>
      </div>
      {result === null ? (
        <LoadingState label={t("projectLoading")} />
      ) : result.ok ? (
        <>
          <div
            className="project-actions"
            role="group"
            aria-label={t("projectSections")}
          >
            <button
              type="button"
              aria-pressed={tab === "overview"}
              onClick={() => setTab("overview")}
            >
              {t("projectOverview")}
            </button>
            <button
              type="button"
              aria-pressed={tab === "versions"}
              onClick={() => {
                setVisitedVersions(true);
                setTab("versions");
              }}
            >
              {t("projectVersions")}
            </button>
            <button
              type="button"
              aria-pressed={tab === "gallery"}
              onClick={() => setTab("gallery")}
            >
              {t("projectGallery")}
            </button>
          </div>
          <div hidden={tab !== "overview"}>
            <ProjectDescription text={result.data.description} />
            {result.data.license && (
              <p>
                {t("projectLicense")} · {result.data.license}
              </p>
            )}
            <div className="project-actions">
              {result.data.links.map((link) => (
                <ProjectLink key={link.kind} url={link.url}>
                  {t(linkLabels[link.kind])}
                </ProjectLink>
              ))}
            </div>
          </div>
          {visitedVersions && (
            <div hidden={tab !== "versions"}>
              <ProjectVersions view={result.data.view} />
            </div>
          )}
          {tab === "gallery" && <Gallery images={result.data.gallery} />}
        </>
      ) : (
        <ErrorState error={result.error} onRetry={retry} />
      )}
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

function Gallery({ images }: { images: ProjectImage[] }) {
  const t = useTranslate();
  const [selected, setSelected] = useState<ProjectImage>();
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
          <button type="button" onClick={() => setSelected(undefined)}>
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
            onClick={() => setSelected(image)}
          >
            <ProjectImagePreview url={image.url} />
          </button>
        ))}
      </div>
    </>
  );
}
