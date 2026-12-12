import { useLayoutEffect, useMemo, useRef, useState } from "react";
import type { KeyboardEvent } from "react";
import { useTranslate } from "../../shared/i18n/LocaleProvider";
import type { TranslationKey } from "../../shared/i18n/messages";
import { captureAnchor, restoreAnchor, visibleRange } from "../catalog-layout";
import type { Anchor } from "../catalog-layout";

const layout = { columns: 1, stride: 56 };

export interface LocalRow {
  key: string;
  title: string;
  subtitle?: string;
  status: TranslationKey;
  source?: string;
}

export function LocalContentRows({
  rows,
  selected,
  onSelect,
  anchors,
  scope,
  table,
  active,
}: {
  rows: LocalRow[];
  selected: string;
  onSelect: (key: string) => void;
  anchors: Map<string, Anchor>;
  scope: string;
  table: boolean;
  active: boolean;
}) {
  const t = useTranslate();
  const viewport = useRef<HTMLDivElement>(null);
  const target = useRef<string>(undefined);
  const [focused, setFocused] = useState<string>();
  const [size, setSize] = useState(0);
  const [top, setTop] = useState(0);
  const keys = useMemo(() => rows.map((row) => row.key), [rows]);
  const inset = table ? 40 : 0;
  const hasRows = rows.length > 0;
  const height = Math.max(0, size - inset);

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !active) return;
    function measure() {
      if (node?.clientHeight) setSize(node.clientHeight);
    }
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, [active, hasRows]);

  useLayoutEffect(() => {
    const node = viewport.current;
    if (!node || !active || !height || !keys.length) return;
    const saved = anchors.get(scope);
    node.scrollTop = saved ? restoreAnchor(keys, layout, saved, height) : 0;
    setTop(node.scrollTop);
  }, [active, anchors, height, keys, scope]);

  useLayoutEffect(() => {
    if (!target.current) return;
    const button = document.getElementById(
      `local-row-${keys.indexOf(target.current)}`,
    );
    if (button instanceof HTMLButtonElement)
      button.focus({ preventScroll: true });
    target.current = undefined;
  }, [keys, top, focused]);

  useLayoutEffect(() => {
    if (focused && !keys.includes(focused)) {
      if (document.activeElement === document.body && hasRows && active) {
        viewport.current?.focus({ preventScroll: true });
      }
      setFocused(undefined);
    }
  }, [active, focused, hasRows, keys]);

  function move(event: KeyboardEvent, index: number) {
    const node = viewport.current;
    if (!node) return;
    const next = {
      ArrowDown: index + 1,
      ArrowUp: index - 1,
      Home: 0,
      End: rows.length - 1,
      PageDown: index + Math.max(1, Math.floor(height / layout.stride)),
      PageUp: index - Math.max(1, Math.floor(height / layout.stride)),
    }[event.key];
    if (next === undefined) return;
    event.preventDefault();
    const rowIndex = Math.max(0, Math.min(next, rows.length - 1));
    if (rowIndex === index) return;
    target.current = keys[rowIndex];
    const start = rowIndex * layout.stride;
    if (start < node.scrollTop) node.scrollTop = start;
    if (start + layout.stride > node.scrollTop + height)
      node.scrollTop = start + layout.stride - height;
    setFocused(keys[rowIndex]);
    setTop(node.scrollTop);
  }

  if (!hasRows) return null;
  const { start, end } = visibleRange(rows.length, layout, top, height);
  const indices = Array.from(
    { length: Math.max(0, end - start) },
    (_, index) => start + index,
  );
  const focusIndex = focused ? keys.indexOf(focused) : -1;
  if (focusIndex >= 0 && !indices.includes(focusIndex)) {
    indices.push(focusIndex);
    indices.sort((a, b) => a - b);
  }

  return (
    <div
      className="local-viewport"
      data-view={table ? "table" : "list"}
      ref={viewport}
      role="region"
      aria-label={t("local.results")}
      tabIndex={0}
      onScroll={(event) => {
        if (!active) return;
        const position = event.currentTarget.scrollTop;
        const anchor = captureAnchor(keys, layout, position);
        if (anchor) anchors.set(scope, anchor);
        setTop(position);
      }}
    >
      <div
        role={table ? "table" : "list"}
        aria-label={t("local.results")}
        aria-rowcount={table ? rows.length + 1 : undefined}
      >
        {table && (
          <div
            className="local-columns local-table-header"
            role="row"
            aria-rowindex={1}
          >
            <div role="columnheader">{t("local.name")}</div>
            <div role="columnheader">{t("local.source")}</div>
            <div role="columnheader">{t("local.status")}</div>
          </div>
        )}
        <div
          className="local-virtual"
          role={table ? "rowgroup" : "presentation"}
          style={{ height: rows.length * layout.stride }}
        >
          {indices.map((index) => {
            const row = rows[index];
            return (
              <div
                key={row.key}
                data-local-row={row.key}
                data-selected={selected === row.key}
                className={table ? "local-row local-columns" : "local-row"}
                style={{ top: index * layout.stride, height: layout.stride }}
                role={table ? "row" : "listitem"}
                aria-rowindex={table ? index + 2 : undefined}
                aria-posinset={table ? undefined : index + 1}
                aria-setsize={table ? undefined : rows.length}
              >
                <div role={table ? "cell" : undefined}>
                  <button
                    className="local-row-trigger"
                    id={`local-row-${index}`}
                    type="button"
                    title={row.title}
                    aria-pressed={selected === row.key}
                    tabIndex={
                      index === (focusIndex >= 0 ? focusIndex : start) ? 0 : -1
                    }
                    onKeyDown={(event) => move(event, index)}
                    onFocus={() => setFocused(row.key)}
                    onClick={() => onSelect(row.key)}
                  >
                    <strong>{row.title}</strong>
                    {row.subtitle && <span>{row.subtitle}</span>}
                  </button>
                </div>
                {table && <span role="cell">{row.source ?? "—"}</span>}
                <span
                  role={table ? "cell" : undefined}
                  className="local-row-status"
                  title={t(row.status)}
                >
                  {t(row.status)}
                </span>
              </div>
            );
          })}
        </div>
      </div>
    </div>
  );
}
