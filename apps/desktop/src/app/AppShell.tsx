import { useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { ErrorBoundary } from "../shared/ui/ErrorBoundary";
import type { Theme } from "../shared/ipc/settings";

const pages = [
  { id: "overview", title: "Обзор" },
  { id: "about", title: "О приложении" },
  { id: "settings", title: "Настройки" },
] as const;

type Page = (typeof pages)[number];

function currentPage(): Page {
  return (
    pages.find((page) => `#${page.id}` === window.location.hash) ?? pages[0]
  );
}

export function AppShell({
  children,
  theme,
}: {
  children: (page: Page["id"]) => ReactNode;
  theme: Theme | undefined;
}) {
  const [page, setPage] = useState(currentPage);
  const heading = useRef<HTMLHeadingElement>(null);
  const previous = useRef(page);

  useEffect(() => {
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
          <nav aria-label="Основная навигация">
            {pages.map((item) => (
              <a
                key={item.id}
                href={`#${item.id}`}
                aria-current={page.id === item.id ? "page" : undefined}
              >
                {item.title}
              </a>
            ))}
          </nav>
        </div>
      </header>
      <main className="shell-width">
        <h1 ref={heading} tabIndex={-1}>
          {page.title}
        </h1>
        <ErrorBoundary key={page.id}>{children(page.id)}</ErrorBoundary>
      </main>
    </>
  );
}
