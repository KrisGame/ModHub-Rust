import { memo, useLayoutEffect, useMemo, useRef, useState } from "react";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import type { Card } from "../shared/ipc/catalog";
import { kindLabels, sourceName } from "./CatalogFilters";
import {
  captureAnchor,
  catalogLayout,
  projectKey,
  restoreAnchor,
  visibleRange,
} from "./catalog-layout";
import type { Anchor, CatalogView } from "./catalog-layout";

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
}: {
  card: Card;
  table: boolean;
  index: number;
  count: number;
}) {
  const t = useTranslate();
  const title = card.title.trim() || t("catalogUntitled");
  const summary = card.summary?.trim() || t("catalogNoSummary");
  const source = sourceName(card.id.source, t);
  const kind = card.kind
    ? t(kindLabels[card.kind])
    : t("catalogUnknownMetadata");
  const author = card.author || t("catalogUnknownMetadata");
  const icon = <ProjectIcon key={card.iconUrl} url={card.iconUrl} />;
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
          <strong title={title}>{title}</strong>
        </div>
        <div role="cell" title={author}>
          {author}
        </div>
        <div role="cell" title={kind}>
          {kind}
        </div>
        <div role="cell">{source}</div>
        <div role="cell" title={summary}>
          {summary}
        </div>
      </div>
    );
  return (
    <div
      className="info-panel catalog-card"
      role="listitem"
      aria-posinset={index + 1}
      aria-setsize={count}
      data-project-key={projectKey(card)}
    >
      {icon}
      <div className="catalog-card-content">
        <h2 title={title}>{title}</h2>
        <span
          className="catalog-card-meta"
          title={[source, kind, author].join(" · ")}
        >
          {source} · {kind} · {author}
        </span>
        <p title={summary}>{summary}</p>
      </div>
    </div>
  );
});

export const CatalogResults = memo(function CatalogResults({
  cards,
  view,
  visible,
}: {
  cards: Card[];
  view: CatalogView;
  visible: boolean;
}) {
  const t = useTranslate();
  const viewport = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });
  const [top, setTop] = useState(0);
  const keys = useMemo(() => cards.map(projectKey), [cards]);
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
  }, [visible, hasCards]);

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !visible || !size.height) return;
    const old = anchor.current;
    const layout = { columns, stride };
    if (old)
      node.scrollTop = restoreAnchor(keys, layout, old, size.height - inset);
    node.scrollLeft = table ? scrollLeft.current : 0;
    setTop(node.scrollTop);
    // Keep the original project ID when it shares a row with an earlier card in a wider grid.
    if (!old || !keys.includes(old.key)) {
      anchor.current = captureAnchor(keys, layout, node.scrollTop);
    }
  }, [visible, view, size, keys, columns, stride, inset, table]);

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
