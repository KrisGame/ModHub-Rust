import type { AppError } from "../shared/ipc/app-error";
import type { Theme } from "../shared/ipc/settings";
import { isTheme } from "../shared/ipc/settings";
import { ErrorState } from "../shared/ui/RequestStatus";

export function ThemeSettings({
  theme,
  readError,
  writeError,
  saving,
  saveConfirmed,
  onSave,
}: {
  theme?: Theme;
  readError?: AppError;
  writeError?: AppError;
  saving: boolean;
  saveConfirmed: boolean;
  onSave: (theme: Theme) => void;
}) {
  return (
    <section className="info-panel" aria-label="Внешний вид">
      {readError && <ErrorState error={readError} />}
      <form
        className="request-state theme-form"
        onSubmit={(event) => {
          event.preventDefault();
          const value = new FormData(event.currentTarget).get("theme");
          if (isTheme(value)) onSave(value);
        }}
      >
        <label htmlFor="theme">Тема интерфейса</label>
        <select
          id="theme"
          name="theme"
          defaultValue={theme ?? ""}
          disabled={saving}
          aria-describedby="theme-status"
          required
        >
          <option value="" disabled>
            Выберите тему
          </option>
          <option value="system">Как в системе</option>
          <option value="light">Светлая</option>
          <option value="dark">Тёмная</option>
        </select>
        <button type="submit" disabled={saving}>
          Сохранить
        </button>
        <p id="theme-status" role="status">
          {saving ? "Сохраняем тему…" : saveConfirmed ? "Тема сохранена." : ""}
        </p>
      </form>
      {writeError && <ErrorState error={writeError} />}
    </section>
  );
}
