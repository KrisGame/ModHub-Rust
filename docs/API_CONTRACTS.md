# Контракты IPC

## get_app_info

Команда без пользовательских аргументов. Доступна локальному WebView главного окна с меткой `main`. Tauri генерирует разрешение `allow-get-app-info` через AppManifest в `build.rs`. Capability `main` выдаёт только это разрешение и применяется на основании `tauri.conf.json`.

| Поле | Тип | Источник |
|---|---|---|
| `name` | string | Название из Tauri PackageInfo |
| `version` | string | Версия приложения из Tauri PackageInfo |
| `platform` | string | Rust `std::env::consts::OS`, например `windows` |
| `architecture` | string | Rust `std::env::consts::ARCH`, например `x86_64` |

Rust сериализует DTO через Serde. Клиент проверяет поля на IPC-границе перед передачей результата в React. `APP_INFO_UNAVAILABLE` означает отказ или недоступный транспорт. `INVALID_APP_INFO` означает ответ, который не соответствует форме DTO. Эти коды относятся к клиентскому адаптеру. UI показывает безопасное сообщение и позволяет повторить запрос. Сведения из сырого исключения остаются вне пользовательского ответа.

Тест Rust вызывает тот же обработчик и проверяет фактическую политику Tauri для меток `main` и `other` в тестовом runtime. Vitest проверяет форму и обработку отказа в клиентском адаптере. Нативный smoke подтверждает загрузку WebView и обмен с Rust отдельно. [Контракт Tauri](https://v2.tauri.app/security/capabilities/).
