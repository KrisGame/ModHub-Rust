import { useEffect, useState } from "react";
import { getAppInfo } from "../shared/ipc/app-info";
import type { AppInfoResult } from "../shared/ipc/app-info";

export function App() {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<AppInfoResult | null>(null);

  useEffect(() => {
    let active = true;
    void getAppInfo().then((outcome) => {
      if (active) setResult(outcome);
    });
    return () => {
      active = false;
    };
  }, [attempt]);

  function retry() {
    setResult(null);
    setAttempt((previous) => previous + 1);
  }

  return (
    <main>
      <header>
        <h1>ModHub</h1>
        <p>Сведения о приложении</p>
      </header>

      {result === null ? (
        <p className="notice" role="status">
          Запрашиваем сведения у ядра…
        </p>
      ) : result.ok ? (
        <section aria-label="Сведения от Rust">
          <p className="status" role="status">
            Ядро Rust отвечает
          </p>
          <dl>
            <div>
              <dt>Приложение</dt>
              <dd>{result.info.name}</dd>
            </div>
            <div>
              <dt>Версия</dt>
              <dd>{result.info.version}</dd>
            </div>
            <div>
              <dt>Платформа</dt>
              <dd>
                {result.info.platform === "windows"
                  ? "Windows"
                  : result.info.platform}
              </dd>
            </div>
            <div>
              <dt>Архитектура</dt>
              <dd>{result.info.architecture}</dd>
            </div>
          </dl>
        </section>
      ) : (
        <section className="notice">
          <p role="alert">
            {result.code === "INVALID_APP_INFO"
              ? "Ядро вернуло сведения в неожиданном формате."
              : "Не удалось получить сведения от ядра."}
          </p>
          <button type="button" onClick={retry}>
            Повторить запрос
          </button>
        </section>
      )}
    </main>
  );
}
