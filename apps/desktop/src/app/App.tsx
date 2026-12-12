import { useRef, useState, useSyncExternalStore } from "react";
import type { AppError } from "../shared/ipc/app-error";
import { getAppInfo } from "../shared/ipc/app-info";
import { getSettings, saveSettings } from "../shared/ipc/settings";
import type { Settings } from "../shared/ipc/settings";
import { ErrorState, LoadingState } from "../shared/ui/RequestStatus";
import { useRequest } from "../shared/ui/useRequest";
import { Icon } from "../shared/ui/Spatial";
import { AppShell } from "./AppShell";
import { DownloadsPage, GlobalActivity } from "./Activity";
import { SettingsForm } from "./SettingsForm";
import { CatalogPage } from "./CatalogPage";
import { ProfilesPage } from "./profiles/ProfilesPage";
import { LocaleProvider, useTranslate } from "../shared/i18n/LocaleProvider";
import { systemLocale } from "../shared/i18n/locale";

function AppInfoPanel({ overview }: { overview: boolean }) {
  const t = useTranslate();
  const { result, retry } = useRequest(getAppInfo);
  const panel = useRef<HTMLElement>(null);

  function retryWithFocus() {
    panel.current?.focus();
    retry();
  }

  return (
    <section
      className={
        overview
          ? "ui-surface info-panel overview-status"
          : "ui-surface info-panel"
      }
      aria-label={t("appInfo")}
      ref={panel}
      tabIndex={-1}
    >
      {result === null ? (
        <LoadingState label={t("loadingInfo")} />
      ) : result.ok ? (
        overview ? (
          <div className="request-state">
            <p className="connection" role="status">
              <span className="ui-status-dot" aria-hidden="true" />
              {t("connected")}
            </p>
            <p className="version">
              {result.data.name} {result.data.version}
            </p>
          </div>
        ) : (
          <dl>
            <div>
              <dt>{t("appName")}</dt>
              <dd>{result.data.name}</dd>
            </div>
            <div>
              <dt>{t("version")}</dt>
              <dd>{result.data.version}</dd>
            </div>
            <div>
              <dt>{t("platform")}</dt>
              <dd>
                {result.data.platform === "windows"
                  ? "Windows"
                  : result.data.platform}
              </dd>
            </div>
            <div>
              <dt>{t("architecture")}</dt>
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

function Overview() {
  const t = useTranslate();
  return (
    <div className="overview-grid">
      <a className="overview-catalog ui-surface" href="#catalog">
        <Icon name="layers" />
        <div>
          <h2>{t("catalog")}</h2>
          <p>{t("catalogOverview")}</p>
        </div>
        <Icon name="arrow" />
      </a>
      <AppInfoPanel overview />
    </div>
  );
}

function subscribeToLanguageChange(callback: () => void) {
  window.addEventListener("languagechange", callback);
  return () => window.removeEventListener("languagechange", callback);
}

export function App() {
  const { result, retry } = useRequest(getSettings, {
    keepResultOnRetry: true,
  });
  const system = useSyncExternalStore(subscribeToLanguageChange, systemLocale);
  const [savedSettings, setSavedSettings] = useState<Settings>();
  const [writeError, setWriteError] = useState<AppError>();
  const [saving, setSaving] = useState(false);
  const [saveConfirmed, setSaveConfirmed] = useState(false);
  const pending = useRef(false);
  const readError = result && !result.ok ? result.error : undefined;
  const settings = savedSettings ?? (result?.ok ? result.data : undefined);
  const preference = settings?.language ?? "system";
  const locale = preference === "system" ? system : preference;

  async function savePreferences(settings: Settings) {
    if (pending.current) return;
    pending.current = true;
    setSaving(true);
    setSaveConfirmed(false);
    setWriteError(undefined);
    try {
      const next = await saveSettings(settings);
      if (next.ok) setSavedSettings(next.data);
      setWriteError(next.ok ? undefined : next.error);
      setSaveConfirmed(next.ok);
    } finally {
      pending.current = false;
      setSaving(false);
    }
  }

  if (result === null) return null;

  return (
    <LocaleProvider locale={locale}>
      <AppShell
        theme={settings?.theme}
        activity={<GlobalActivity />}
        catalog={(visible) => <CatalogPage visible={visible} />}
        profiles={(visible, profileId) => (
          <ProfilesPage visible={visible} profileId={profileId} />
        )}
      >
        {(page) => {
          if (page === "overview") return <Overview />;
          if (page === "downloads") return <DownloadsPage />;
          if (page === "about") return <AppInfoPanel overview={false} />;
          if (readError && readError.code !== "SETTINGS_INVALID") {
            return <ErrorState error={readError} onRetry={retry} />;
          }
          return (
            <SettingsForm
              settings={settings}
              readError={settings === undefined ? readError : undefined}
              writeError={writeError}
              saving={saving}
              saveConfirmed={saveConfirmed}
              onSave={savePreferences}
            />
          );
        }}
      </AppShell>
    </LocaleProvider>
  );
}
