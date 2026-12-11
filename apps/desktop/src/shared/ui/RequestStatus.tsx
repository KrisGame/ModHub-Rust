import { useTranslate } from "../i18n/LocaleProvider";
import type { AppError } from "../ipc/app-error";

export function LoadingState({ label }: { label: string }) {
  return (
    <p className="request-state ui-loading" role="status">
      <span className="ui-skeleton" aria-hidden="true" />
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
  const t = useTranslate();
  return (
    <div className="request-state ui-error">
      <div role="alert">
        <p>{t(error.message_key)}</p>
        {error.correlation_id && (
          <small>
            {t("diagnostic")} {error.correlation_id}
          </small>
        )}
      </div>
      {error.retryable && onRetry && (
        <button type="button" onClick={onRetry}>
          {t("retry")}
        </button>
      )}
    </div>
  );
}
