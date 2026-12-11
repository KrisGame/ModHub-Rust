import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { ErrorBoundary } from "../shared/ui/ErrorBoundary";
import { Icon, PageHeader, Tooltip } from "../shared/ui/Spatial";
import type { Theme } from "../shared/ipc/settings";

import { useTranslate } from "../shared/i18n/LocaleProvider";

const pages = ["overview", "catalog", "settings", "about"] as const;

type Page = (typeof pages)[number];

function currentPage(): Page {
  return pages.find((page) => `#${page}` === window.location.hash) ?? pages[0];
}

export function AppShell({
  children,
  catalog,
  theme,
  activity,
}: {
  children: (page: Page) => ReactNode;
  catalog: (visible: boolean) => ReactNode;
  theme: Theme | undefined;
  activity?: ReactNode;
}) {
  const t = useTranslate();
  const [page, setPage] = useState(currentPage);
  const heading = useRef<HTMLHeadingElement>(null);
  const previous = useRef(page);
  const catalogScroll = useRef(0);

  useLayoutEffect(() => {
    const root = document.documentElement;
    if (theme) root.dataset.theme = theme;
    return () => {
      delete root.dataset.theme;
    };
  }, [theme]);

  useEffect(() => {
    function onNavigate() {
      setPage(currentPage());
    }
    window.addEventListener("hashchange", onNavigate);
    return () => window.removeEventListener("hashchange", onNavigate);
  }, []);

  useLayoutEffect(() => {
    if (previous.current !== page) {
      heading.current?.focus({ preventScroll: true });
      window.scrollTo({
        top: page === "catalog" ? catalogScroll.current : 0,
        behavior: "instant",
      });
    }
    previous.current = page;
    if (page !== "catalog") return;
    const remember = () => {
      catalogScroll.current = window.scrollY;
    };
    window.addEventListener("scroll", remember, { passive: true });
    return () => window.removeEventListener("scroll", remember);
  }, [page]);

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
                <span>{t(item)}</span>
              </a>
            </Tooltip>
          ))}
        </nav>
      </header>
      <main
        className={
          page === "catalog" ? "workspace workspace-catalog" : "workspace"
        }
        aria-labelledby="workspace-heading"
      >
        <PageHeader ref={heading}>{t(page)}</PageHeader>
        <div hidden={page !== "catalog"}>
          <ErrorBoundary>{catalog(page === "catalog")}</ErrorBoundary>
        </div>
        {page !== "catalog" && (
          <ErrorBoundary key={page}>{children(page)}</ErrorBoundary>
        )}
      </main>
      {activity != null && (
        <aside className="shell-activity ui-glass" aria-label={t("activity")}>
          {activity}
        </aside>
      )}
    </div>
  );
}
