import type { AppError } from "../shared/ipc/app-error";
import type { Settings } from "../shared/ipc/settings";
import { useTranslate } from "../shared/i18n/LocaleProvider";
import { isLanguage, isTheme } from "../shared/ipc/settings";
import { ErrorState } from "../shared/ui/RequestStatus";

export function SettingsForm({
  settings,
  readError,
  writeError,
  saving,
  saveConfirmed,
  onSave,
}: {
  settings?: Settings;
  readError?: AppError;
  writeError?: AppError;
  saving: boolean;
  saveConfirmed: boolean;
  onSave: (settings: Settings) => void;
}) {
  const t = useTranslate();
  return (
    <section className="ui-surface info-panel" aria-label={t("appearance")}>
      {readError && <ErrorState error={readError} />}
      <form
        className="request-state theme-form"
        onSubmit={(event) => {
          event.preventDefault();
          const fields = new FormData(event.currentTarget);
          const theme = fields.get("theme");
          const language = fields.get("language");
          if (isTheme(theme) && isLanguage(language))
            onSave({ theme, language });
        }}
      >
        <label htmlFor="theme">{t("theme")}</label>
        <select
          id="theme"
          name="theme"
          defaultValue={settings?.theme ?? ""}
          disabled={saving}
          aria-describedby="theme-status"
          required
        >
          <option value="" disabled>
            {t("chooseTheme")}
          </option>
          <option value="system">{t("system")}</option>
          <option value="light">{t("light")}</option>
          <option value="dark">{t("dark")}</option>
        </select>
        <label htmlFor="language">{t("language")}</label>
        <select
          id="language"
          name="language"
          disabled={saving}
          defaultValue={settings?.language ?? "system"}
        >
          <option value="system">{t("system")}</option>
          <option value="ru" lang="ru">
            Русский
          </option>
          <option value="en" lang="en">
            English
          </option>
        </select>
        <button type="submit" disabled={saving}>
          {t("save")}
        </button>
        <p id="theme-status" role="status">
          {saving ? t("saving") : saveConfirmed ? t("saved") : ""}
        </p>
      </form>
      {writeError && <ErrorState error={writeError} />}
    </section>
  );
}
