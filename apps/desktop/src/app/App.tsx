import { useRef, useState } from "react";
import type { AppError } from "../shared/ipc/app-error";
import { getAppInfo } from "../shared/ipc/app-info";
import { getSettings, saveSettings } from "../shared/ipc/settings";
import type { Theme } from "../shared/ipc/settings";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { useRequest } from "../shared/ui/useRequest";
import { AppShell } from "./AppShell";
import { ThemeSettings } from "./ThemeSettings";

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
  const { result, retry } = useRequest(getSettings);
  const [savedTheme, setSavedTheme] = useState<Theme>();
  const [writeError, setWriteError] = useState<AppError>();
  const [saving, setSaving] = useState(false);
  const [saveConfirmed, setSaveConfirmed] = useState(false);
  const pending = useRef(false);
  const readError = result && !result.ok ? result.error : undefined;
  const theme = savedTheme ?? (result?.ok ? result.data.theme : undefined);

  async function saveTheme(theme: Theme) {
    if (pending.current) return;
    pending.current = true;
    setSaving(true);
    setSaveConfirmed(false);
    setWriteError(undefined);
    try {
      const next = await saveSettings({ theme });
      if (next.ok) setSavedTheme(next.data.theme);
      setWriteError(next.ok ? undefined : next.error);
      setSaveConfirmed(next.ok);
    } finally {
      pending.current = false;
      setSaving(false);
    }
  }

  return (
    <AppShell theme={theme}>
      {(page) => {
        if (page !== "settings")
          return <AppInfoPanel overview={page === "overview"} />;
        if (result === null) return <LoadingState label="Читаем настройки…" />;
        if (readError && readError.code !== "SETTINGS_INVALID") {
          return <ErrorState error={readError} onRetry={retry} />;
        }
        return (
          <ThemeSettings
            theme={theme}
            readError={theme === undefined ? readError : undefined}
            writeError={writeError}
            saving={saving}
            saveConfirmed={saveConfirmed}
            onSave={saveTheme}
          />
        );
      }}
    </AppShell>
  );
}
