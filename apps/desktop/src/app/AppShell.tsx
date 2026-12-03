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
  theme,
}: {
  children: (page: Page) => ReactNode;
  theme: Theme | undefined;
}) {
  const t = useTranslate();
  const [page, setPage] = useState(currentPage);
  const heading = useRef<HTMLHeadingElement>(null);
  const previous = useRef(page);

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

  useEffect(() => {
    if (previous.current !== page) heading.current?.focus();
    previous.current = page;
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
      <main className="shell-width">
        <h1 ref={heading} tabIndex={-1}>
          {t(page)}
        </h1>
        <ErrorBoundary key={page}>{children(page)}</ErrorBoundary>
      </main>
    </>
  );
}
