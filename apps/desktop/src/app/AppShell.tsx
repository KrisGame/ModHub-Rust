import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { ErrorBoundary } from "../shared/ui/ErrorBoundary";
import type { Theme } from "../shared/ipc/settings";

import { useTranslate } from "../shared/i18n/LocaleProvider";

const pages = ["overview", "catalog", "about", "settings"] as const;

type Page = (typeof pages)[number];

function currentPage(): Page {
  return pages.find((page) => `#${page}` === window.location.hash) ?? pages[0];
}

export function AppShell({
  children,
  catalog,
  theme,
}: {
  children: (page: Page) => ReactNode;
  catalog: (visible: boolean) => ReactNode;
  theme: Theme | undefined;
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
    <>
      <header className="shell-bar">
        <div className="shell-width shell-bar-inner">
          <span className="wordmark">ModHub</span>
          <nav aria-label={t("navigation")}>
            {pages.map((item) => (
              <a
                key={item}
                href={`#${item}`}
                aria-current={page === item ? "page" : undefined}
              >
                {t(item)}
              </a>
            ))}
          </nav>
        </div>
      </header>
      <main
        className={
          page === "catalog" ? "shell-width shell-catalog" : "shell-width"
        }
      >
        <h1 ref={heading} tabIndex={-1}>
          {t(page)}
        </h1>
        <div hidden={page !== "catalog"}>
          <ErrorBoundary>{catalog(page === "catalog")}</ErrorBoundary>
        </div>
        {page !== "catalog" && (
          <ErrorBoundary key={page}>{children(page)}</ErrorBoundary>
        )}
      </main>
    </>
  );
}
