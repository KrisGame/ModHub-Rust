import type { AppError } from "../ipc/app-error";

const messages: Record<AppError["message_key"], string> = {
  "error.invalid_request": "Ядро отклонило запрос.",
  "error.path_invalid": "Каталог данных приложения недоступен.",
  "error.storage_unavailable": "Не удалось открыть хранилище.",
  "error.storage_migration_failed": "Не удалось обновить схему хранилища.",
  "error.settings_invalid":
    "Сохранённая тема повреждена. Выберите тему и сохраните её.",
  "error.settings_read_failed": "Не удалось прочитать настройки.",
  "error.settings_write_failed": "Не удалось сохранить тему.",
  "error.invalid_settings_response":
    "Ядро вернуло настройки в неожиданном формате.",
  "error.job_not_found": "Задача больше недоступна.",
  "error.job_capacity": "Дождитесь завершения активной задачи.",
  "error.job_unavailable": "Фоновые задачи сейчас недоступны.",
  "error.job_failed": "Фоновая задача завершилась с ошибкой.",
  "error.job_interrupted": "Фоновая задача прервана.",
  "error.invalid_job_response":
    "Ядро вернуло данные задачи в неожиданном формате.",
  "error.ipc_unavailable": "Не удалось связаться с ядром.",
  "error.invalid_app_info": "Ядро вернуло сведения в неожиданном формате.",
  "error.ui_failure": "Не удалось отобразить содержимое.",
};

export function LoadingState({ label }: { label: string }) {
  return (
    <p className="request-state" role="status">
      {label}
    </p>
  );
}

export function ErrorState({
  error,
  onRetry,
}: {
  error: AppError;
  onRetry?: () => void;
}) {
  return (
    <div className="request-state">
      <div role="alert">
        <p>{messages[error.message_key]}</p>
        {error.correlation_id && (
          <small>Код для диагностики: {error.correlation_id}</small>
        )}
      </div>
      {error.retryable && onRetry && (
        <button type="button" onClick={onRetry}>
          Повторить
        </button>
      )}
    </div>
  );
}
