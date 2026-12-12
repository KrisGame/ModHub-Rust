import { Tooltip } from "../shared/ui/Spatial";
import type { Profile } from "../shared/ipc/profiles";
import { metadataHint } from "./CatalogTarget";
import { memo, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { Card } from "../shared/ipc/catalog";
import { sourceIdKey } from "../shared/ipc/catalog";
import { kindLabels, sourceName } from "./CatalogFilters";
import {
  captureAnchor,
  catalogLayout,
  projectKey,
  restoreAnchor,
  visibleRange,
} from "./catalog-layout";
import type { Anchor, CatalogCard, CatalogView } from "./catalog-layout";

function listingDetails(listing: Card, t: ReturnType<typeof useTranslate>) {
  const types = listing.kinds?.map((kind) => t(kindLabels[kind])).join(", ");
  const versions = listing.gameVersions?.join(", ");
  const loaders = listing.loaders
    ?.map(
      (loader) =>
        ({
          fabric: "Fabric",
          forge: "Forge",
          neo_forge: "NeoForge",
          quilt: "Quilt",
        })[loader],
    )
    .join(", ");
  return [
    sourceName(listing.id.source, t),
    listing.title,
    listing.author,
    listing.downloads !== undefined
      ? "↓ " + listing.downloads.toLocaleString()
      : undefined,
    listing.categories?.join(" · "),
    types,
    loaders,
    versions,
    ...(loaders || versions ? [t("catalogListingFacets")] : []),
  ]
    .filter(Boolean)
    .join("\n");
}

const ProjectIcon = memo(function ProjectIcon({ url }: { url?: string }) {
  const [failed, setFailed] = useState(false);
  return (
    <span className="catalog-icon" aria-hidden="true">
      {url && !failed ? (
        <img
          src={url}
          alt=""
          decoding="async"
          referrerPolicy="no-referrer"
          onError={() => setFailed(true)}
        />
      ) : (
        "◇"
      )}
    </span>
  );
});

const ProjectResult = memo(function ProjectResult({
  card,
  table,
  index,
  count,
  onOpen,
  active,
  draftKeys,
  target,
}: {
  card: CatalogCard;
  table: boolean;
  index: number;
  count: number;
  onOpen: (
    card: CatalogCard,
    trigger: HTMLButtonElement,
    versions?: boolean,
  ) => void;
  active?: string;
  draftKeys: ReadonlySet<string>;
  target?: Profile;
}) {
  const t = useTranslate();
  const title = card.title.trim() || t("catalogUntitled");
  const summary = card.summary?.trim() || t("catalogNoSummary");
  const sources = card.listings ?? [card];

  const details = sources
    .map((listing) => listingDetails(listing, t))
    .join("\n\n");
  const kind = card.kind
    ? t(kindLabels[card.kind])
    : t("catalogUnknownMetadata");
  const author = card.author || t("catalogUnknownMetadata");
  const icon = <ProjectIcon key={card.iconUrl} url={card.iconUrl} />;
  const selected = sources.some((item) => sourceIdKey(item.id) === active);
  const added = sources.some((item) => draftKeys.has(sourceIdKey(item.id)));
  const action = (
    <button
      className="discovery-add"
      title={t(added ? "previewInDraft" : "previewAddToDraft")}
      aria-label={
        t(added ? "previewInDraft" : "previewAddToDraft") + " · " + title
      }
      onClick={(event) => onOpen(card, event.currentTarget, true)}
    >
      {added ? "✓" : "+"}
    </button>
  );
  const trigger = (
    <Tooltip label={title} overflowOnly>
      <button
        type="button"
        className="catalog-project-trigger"
        aria-pressed={selected}
        onClick={(event) => onOpen(card, event.currentTarget)}
      >
        {title}
      </button>
    </Tooltip>
  );
  if (table)
    return (
      <div
        className="catalog-table-row"
        role="row"
        aria-rowindex={index + 2}
        data-project-key={projectKey(card)}
      >
        <div role="cell" className="catalog-table-project">
          {icon}
          {trigger}
          {target?.loader !== "vanilla" && action}
        </div>
        <div role="cell" title={author}>
          {author}
        </div>
        <div role="cell" title={kind}>
          {kind}
        </div>
        <div role="cell" className="catalog-table-sources" title={details}>
          {sources.map((listing) => (
            <span key={listing.id.source}>
              {sourceName(listing.id.source, t)}
            </span>
          ))}
        </div>
        <div role="cell" title={summary}>
          {summary}
        </div>
      </div>
    );
  return (
    <div
      className="catalog-card ui-card"
      role="listitem"
      aria-posinset={index + 1}
      aria-setsize={count}
      data-project-key={projectKey(card)}
    >
      {icon}
      {target?.loader !== "vanilla" && action}
      <div className="catalog-card-content">
        <h2>{trigger}</h2>
        <span className="catalog-card-meta" title={details}>
          {sources
            .map((item) =>
              [
                sourceName(item.id.source, t),
                item.downloads !== undefined
                  ? "↓ " + item.downloads.toLocaleString()
                  : null,
              ]
                .filter(Boolean)
                .join(" "),
            )
            .join(" · ")}
        </span>
        <p title={summary}>{summary}</p>
        <span className="catalog-facets" title={details}>
          {[kind, ...(card.categories ?? []), author].join(" · ")}
        </span>
        <span className="catalog-facets" title={details}>
          {[
            target ? t(metadataHint(card, target)) : null,
            card.loaders?.join(" · "),
            card.gameVersions?.slice(-3).join(", "),
          ]
            .filter(Boolean)
            .join(" · ")}
        </span>
      </div>
    </div>
  );
});

export const CatalogResults = memo(function CatalogResults({
  cards,
  view,
  visible,
  onOpen,
  active,
  draftKeys,
  target,
}: {
  cards: CatalogCard[];
  view: CatalogView;
  visible: boolean;
  onOpen: (
    card: CatalogCard,
    trigger: HTMLButtonElement,
    versions?: boolean,
  ) => void;
  active?: string;
  draftKeys: ReadonlySet<string>;
  target?: Profile;
}) {
  const t = useTranslate();
  const viewport = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [top, setTop] = useState(0);
  const keys = useMemo(() => cards.map(projectKey), [cards]);
  const aliases = useMemo(() => {
    const map = new Map<string, string>();
    for (const card of cards)
      for (const listing of card.listings ?? [])
        map.set(sourceIdKey(listing.id), projectKey(card));
    return map;
  }, [cards]);
  const layout = catalogLayout(view, size.width);
  const { columns, stride } = layout;
  const table = view === "table";
  const inset = table ? 40 : 0;
  const anchor = useRef<Anchor>(undefined);
  const scrollLeft = useRef(0);
  const hasCards = cards.length > 0;

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !visible) return;
    function measure() {
      if (!node?.clientWidth) return;
      const width = node.clientWidth;
      const height = node.clientHeight;
      setSize((current) =>
        current.width === width && current.height === height
          ? current
          : { width, height },
      );
    }
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [visible, hasCards, active]);

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !visible || !size.height) return;
    const old = anchor.current;
    const layout = { columns, stride };
    if (old)
      node.scrollTop = restoreAnchor(
        keys,
        layout,
        old,
        size.height - inset,
        aliases,
      );
    node.scrollLeft = table ? scrollLeft.current : 0;
    setTop(node.scrollTop);
    // Keep the original project ID when it shares a row with an earlier card in a wider grid.
    if (!old || (!keys.includes(old.key) && !aliases.has(old.key))) {
      anchor.current = captureAnchor(keys, layout, node.scrollTop);
    }
  }, [visible, view, size, keys, columns, stride, inset, table, aliases]);

  if (!cards.length) return null;
  const { start, end, rows } = visibleRange(
    cards.length,
    layout,
    top,
    Math.max(0, size.height - inset),
  );
  const label = t("catalogResults");
  return (
    <div
      className="catalog-viewport"
      data-view={view}
      ref={viewport}
      role="region"
      aria-label={label}
      tabIndex={0}
      onScroll={(event) => {
        if (!visible) return;
        const node = event.currentTarget;
        const position = node.scrollTop;
        if (table) scrollLeft.current = node.scrollLeft;
        if (Math.abs(position - top) > 0.5) {
          anchor.current = captureAnchor(keys, layout, position);
          setTop(position);
        }
      }}
    >
      <div
        className="catalog-result-body"
        role={table ? "table" : "list"}
        aria-label={label}
        aria-rowcount={table ? cards.length + 1 : undefined}
      >
        {table && (
          <div
            className="catalog-table-row catalog-table-header"
            role="row"
            aria-rowindex={1}
          >
            <div role="columnheader">{t("catalogProject")}</div>
            <div role="columnheader">{t("catalogAuthor")}</div>
            <div role="columnheader">{t("catalogKind")}</div>
            <div role="columnheader">{t("catalogSource")}</div>
            <div role="columnheader">{t("catalogDescription")}</div>
          </div>
        )}
        <div
          className="catalog-virtual-body"
          role={table ? "rowgroup" : "presentation"}
          style={{ height: rows * layout.stride }}
        >
          {Array.from({ length: Math.max(0, end - start) }, (_, offset) => {
            const row = start + offset;
            const index = row * layout.columns;
            const results = cards
              .slice(index, index + layout.columns)
              .map((card, column) => (
                <ProjectResult
                  key={projectKey(card)}
                  card={card}
                  table={table}
                  index={index + column}
                  count={cards.length}
                  onOpen={onOpen}
                  active={active}
                  draftKeys={draftKeys}
                  target={target}
                />
              ));
            return (
              <div
                key={row}
                role="presentation"
                className="catalog-virtual-row"
                style={{
                  top: row * layout.stride,
                  gridTemplateColumns: `repeat(${layout.columns},minmax(0,1fr))`,
                }}
              >
                {results}
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
});
