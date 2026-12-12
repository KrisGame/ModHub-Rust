import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { ErrorBoundary } from "../shared/ui/ErrorBoundary";
import { Icon, PageHeader, Tooltip } from "../shared/ui/Spatial";
import type { Theme } from "../shared/ipc/settings";

import { useTranslate } from "../shared/i18n/LocaleProvider";

const pages = [
  "overview",
  "catalog",
  "profiles",
  "downloads",
  "settings",
  "about",
] as const;

type Page = (typeof pages)[number];

function route() {
  return window.location.hash;
}

export function AppShell({
  children,
  catalog,
  profiles,
  theme,
  activity,
}: {
  children: (page: Page) => ReactNode;
  catalog: (visible: boolean) => ReactNode;
  profiles: (visible: boolean, profileId: string | null) => ReactNode;
  theme: Theme | undefined;
  activity?: ReactNode;
}) {
  const t = useTranslate();
  const [hash, setHash] = useState(route);
  const profileId = /^#profiles\/([0-9a-f-]{36})$/i.exec(hash)?.[1] ?? null;
  const page = profileId
    ? "profiles"
    : (pages.find((item) => `#${item}` === hash) ?? pages[0]);
  const heading = useRef<HTMLHeadingElement>(null);
  const previous = useRef(hash);
  const catalogScroll = useRef(0);
  const libraryScroll = useRef(0);
  const library = page === "profiles" && profileId === null;

  useLayoutEffect(() => {
    const root = document.documentElement;
    if (theme) root.dataset.theme = theme;
    return () => {
      delete root.dataset.theme;
    };
  }, [theme]);

  useEffect(() => {
    function onNavigate() {
      setHash(route());
    }
    window.addEventListener("hashchange", onNavigate);
    return () => window.removeEventListener("hashchange", onNavigate);
  }, []);

  useLayoutEffect(() => {
    if (previous.current !== hash) {
      heading.current?.focus({ preventScroll: true });
      window.scrollTo({
        top:
          page === "catalog"
            ? catalogScroll.current
            : library
              ? libraryScroll.current
              : 0,
        behavior: "instant",
      });
    }
    previous.current = hash;
    if (page !== "catalog" && !library) return;
    const remember = () => {
      if (library) libraryScroll.current = window.scrollY;
      else catalogScroll.current = window.scrollY;
    };
    window.addEventListener("scroll", remember, { passive: true });
    return () => window.removeEventListener("scroll", remember);
  }, [hash, library, page]);

  return (
    <div className="spatial-shell">
      <a
        className="skip-link"
        href="#workspace-heading"
        onClick={(event) => {
          event.preventDefault();
          heading.current?.focus();
        }}
      >
        {t("skipToWorkspace")}
      </a>
      <header className="shell-navigation ui-glass">
        <div className="shell-brand">
          <span className="brand-mark">
            <Icon name="brand" />
          </span>
          <span className="wordmark">ModHub</span>
        </div>
        <nav className="shell-links" aria-label={t("navigation")}>
          {pages.map((item) => (
            <Tooltip key={item} label={t(item)}>
              <a
                href={`#${item}`}
                aria-label={t(item)}
                aria-current={page === item ? "page" : undefined}
              >
                <Icon name={item} />
                <span>{t(item === "about" ? "aboutNav" : item)}</span>
              </a>
            </Tooltip>
          ))}
        </nav>
      </header>
      <main
        className={
          page === "catalog" || page === "profiles"
            ? "workspace workspace-catalog"
            : "workspace"
        }
        aria-labelledby="workspace-heading"
      >
        <PageHeader ref={heading}>
          {t(profileId ? "profiles.workspace" : page)}
        </PageHeader>
        <div hidden={page !== "catalog"}>
          <ErrorBoundary>{catalog(page === "catalog")}</ErrorBoundary>
        </div>
        <div hidden={page !== "profiles"}>
          <ErrorBoundary>
            {profiles(page === "profiles", profileId)}
          </ErrorBoundary>
        </div>
        {page !== "catalog" && page !== "profiles" && (
          <ErrorBoundary key={page}>{children(page)}</ErrorBoundary>
        )}
      </main>
      {activity != null && (
        <aside className="shell-activity" aria-label={t("activity")}>
          {activity}
        </aside>
      )}
    </div>
  );
}
