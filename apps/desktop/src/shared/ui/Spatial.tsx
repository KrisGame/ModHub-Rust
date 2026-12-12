import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import type { ComponentProps, ReactNode } from "react";
import { createPortal } from "react-dom";

const icons = {
  brand: "M3 16V8l7-4 7 4v8l-7 4-7-4Zm0-8 7 4 7-4m-7 4v8m5-12 5 3v8l-5 3",
  overview: "M3 3h7v7H3zm11 0h7v7h-7zM3 14h7v7H3zm11 0h7v7h-7z",
  catalog: "M4 5h16M4 12h16M4 19h16m-12-14v14",
  profiles: "M3 7h7l2 2h9v10H3zM5 7V4h12v5",
  downloads: "M12 3v12m-5-5 5 5 5-5M4 16v5h16v-5",
  settings: "M4 6h16M4 12h16M4 18h16M8 3v6m8 0v6m-5 0v6",
  about: "M12 11v6m0-10v.1M22 12a10 10 0 1 1-20 0 10 10 0 0 1 20 0Z",
  search: "M20 20l-4.1-4.1M18 11a7 7 0 1 1-14 0 7 7 0 0 1 14 0Z",
  arrow: "M4 12h16m-6-6 6 6-6 6",
  layers: "m2 8 10-5 10 5-10 5-10-5Zm0 5 10 5 10-5M2 18l10 5 10-5",
} as const;

export function Icon({ name }: { name: keyof typeof icons }) {
  return (
    <svg className="ui-icon" viewBox="0 0 24 24" aria-hidden="true">
      <path d={icons[name]} />
    </svg>
  );
}

export function PageHeader({ ref, children }: ComponentProps<"h1">) {
  return (
    <header className="page-header">
      <h1 ref={ref} id="workspace-heading" tabIndex={-1}>
        {children}
      </h1>
    </header>
  );
}

export function ContextPanel({
  className = "",
  ...props
}: ComponentProps<"section">) {
  return <section className={`ui-context ui-glass ${className}`} {...props} />;
}

export function Dialog({
  ref,
  title,
  children,
  onCancel,
}: {
  ref: ComponentProps<"dialog">["ref"];
  title: string;
  children: ReactNode;
  onCancel?: ComponentProps<"dialog">["onCancel"];
}) {
  const titleId = useId();
  return (
    <dialog
      ref={ref}
      className="ui-dialog ui-surface"
      aria-labelledby={titleId}
      onCancel={onCancel}
    >
      <h2 id={titleId}>{title}</h2>
      {children}
    </dialog>
  );
}

export function SearchInput(props: Omit<ComponentProps<"input">, "type">) {
  return (
    <div className="ui-search">
      <Icon name="search" />
      <input {...props} type="search" />
    </div>
  );
}

export function EmptyState({ children }: { children: ReactNode }) {
  return (
    <div className="ui-empty ui-surface">
      <Icon name="search" />
      <p>{children}</p>
    </div>
  );
}

// The portal keeps rail tooltips outside the sticky navigation and its stacking context.
export function Tooltip({
  label,
  overflowOnly = false,
  children,
}: {
  label: string;
  overflowOnly?: boolean;
  children: ReactNode;
}) {
  const trigger = useRef<HTMLSpanElement>(null);
  const bubble = useRef<HTMLSpanElement>(null);
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [dismissed, setDismissed] = useState(false);
  const [rail, setRail] = useState(false);
  const visible = (overflowOnly || rail) && !dismissed && (hovered || focused);
  function shouldShow() {
    const child = trigger.current?.firstElementChild;
    return !overflowOnly || (!!child && child.scrollWidth > child.clientWidth);
  }

  useEffect(() => {
    if (overflowOnly) return;
    const media = window.matchMedia(
      "(min-width: 701px) and (max-width: 980px)",
    );
    function sync() {
      setRail(media.matches);
    }
    sync();
    media.addEventListener("change", sync);
    return () => media.removeEventListener("change", sync);
  }, [overflowOnly]);

  useLayoutEffect(() => {
    if (!visible) return;
    function position() {
      const anchor = trigger.current?.getBoundingClientRect();
      const element = bubble.current;
      if (!anchor || !element) return;
      const viewport = document.documentElement;
      const gutter = 8;
      const right = anchor.right + gutter;
      const x =
        right + element.offsetWidth + gutter <= viewport.clientWidth
          ? right
          : Math.max(gutter, anchor.left - gutter - element.offsetWidth);
      const centered = anchor.top + (anchor.height - element.offsetHeight) / 2;
      const y = Math.max(
        gutter,
        Math.min(
          centered,
          viewport.clientHeight - element.offsetHeight - gutter,
        ),
      );
      element.style.left = `${x}px`;
      element.style.top = `${y}px`;
    }
    function escape(event: KeyboardEvent) {
      if (event.key === "Escape") setDismissed(true);
    }
    position();
    window.addEventListener("resize", position);
    window.addEventListener("scroll", position, true);
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("resize", position);
      window.removeEventListener("scroll", position, true);
      window.removeEventListener("keydown", escape);
    };
  }, [label, visible]);

  return (
    <span
      className="ui-tooltip-anchor"
      ref={trigger}
      onPointerEnter={() => {
        setHovered(shouldShow());
        setDismissed(false);
      }}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => {
        setFocused(shouldShow());
        setDismissed(false);
      }}
      onBlur={() => setFocused(false)}
    >
      {children}
      {visible &&
        createPortal(
          <span
            className="ui-tooltip ui-surface"
            ref={bubble}
            role="tooltip"
            aria-hidden="true"
          >
            {label}
          </span>,
          document.body,
        )}
    </span>
  );
}

export function Tabs<Value extends string>({
  label,
  items,
  active,
  onChange,
}: {
  label: string;
  items: readonly { value: Value; label: string; panel: ReactNode }[];
  active: Value;
  onChange: (value: Value) => void;
}) {
  const id = useId();
  return (
    <>
      <div role="tablist" aria-label={label} className="ui-tabs">
        {items.map((item, index) => (
          <button
            type="button"
            key={item.value}
            id={`${id}-${item.value}`}
            role="tab"
            aria-selected={active === item.value}
            aria-controls={`${id}-panel-${item.value}`}
            tabIndex={active === item.value ? 0 : -1}
            onClick={() => onChange(item.value)}
            onKeyDown={(event) => {
              const last = items.length - 1;
              const indexes: Record<string, number> = {
                ArrowLeft: index === 0 ? last : index - 1,
                ArrowRight: index === last ? 0 : index + 1,
                Home: 0,
                End: last,
              };
              const next = items[indexes[event.key]];
              if (!next) return;
              event.preventDefault();
              onChange(next.value);
              document.getElementById(`${id}-${next.value}`)?.focus();
            }}
          >
            {item.label}
          </button>
        ))}
      </div>
      {items.map((item) => (
        <div
          key={item.value}
          id={`${id}-panel-${item.value}`}
          role="tabpanel"
          aria-labelledby={`${id}-${item.value}`}
          hidden={active !== item.value}
          tabIndex={0}
        >
          {item.panel}
        </div>
      ))}
    </>
  );
}
