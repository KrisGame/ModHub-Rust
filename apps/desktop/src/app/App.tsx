import { useRef } from "react";
import { getAppInfo } from "../shared/ipc/app-info";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { useRequest } from "../shared/ui/useRequest";
import { AppShell } from "./AppShell";

function AppInfoPanel({ overview }: { overview: boolean }) {
  const { result, retry } = useRequest(getAppInfo);
  const panel = useRef<HTMLElement>(null);

  function retryWithFocus() {
    panel.current?.focus();
    retry();
  }

  return (
    <section
      className="info-panel"
      aria-label="Сведения от Rust"
      ref={panel}
      tabIndex={-1}
    >
      {result === null ? (
        <LoadingState label="Запрашиваем сведения у ядра…" />
      ) : result.ok ? (
        overview ? (
          <div className="request-state">
            <p className="connection" role="status">
              Ядро Rust отвечает
            </p>
            <p className="version">
              {result.data.name} {result.data.version}
            </p>
          </div>
        ) : (
          <dl>
            <div>
              <dt>Приложение</dt>
              <dd>{result.data.name}</dd>
            </div>
            <div>
              <dt>Версия</dt>
              <dd>{result.data.version}</dd>
            </div>
            <div>
              <dt>Платформа</dt>
              <dd>
                {result.data.platform === "windows"
                  ? "Windows"
                  : result.data.platform}
              </dd>
            </div>
            <div>
              <dt>Архитектура</dt>
              <dd>{result.data.architecture}</dd>
            </div>
          </dl>
        )
      ) : (
        <ErrorState error={result.error} onRetry={retryWithFocus} />
      )}
    </section>
  );
}

export function App() {
  return (
    <AppShell>
      {(page) => <AppInfoPanel overview={page === "overview"} />}
    </AppShell>
  );
}
