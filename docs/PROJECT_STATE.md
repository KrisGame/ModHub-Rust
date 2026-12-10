# Состояние ModHub

## Current stage

E00–E06 приняты локально. Этап E07 декомпозирован на 9 самостоятельных срезов (`MH-E07-01`–`MH-E07-09`). Реализованы срезы `MH-E07-01` (профили, изоляция каталогов и IPC), `MH-E07-02` (долговечный черновик `build_drafts` в SQLite `0004_drafts.sql`, `profile_lockfile` и реальный read-only `ProfileInstalledSnapshot`) и `MH-E07-03` (централизованный Download Manager поверх SQLite `0005_downloads.sql` и `JobManager`, потоковое скачивание в `staging/downloads/`, безопасное возобновление Range/ETag/If-Range, проверка SHA-256/SHA-1/SHA-512 и публикация в `cache/artifacts/sha256/`, политики URL/SSRF/CurseForge и типизированная модель состояния для Adaptive Spatial UI).

## Current task

MH-E07-03 завершён. Очередь загрузок и кеш артефактов хранятся в SQLite (`0005_downloads.sql`, `STRICT` + `CHECK`, дедупликация активных загрузок и запрет `?`/`#` в `target_url`), потоковая запись идёт через `AppPaths` в `staging/downloads/<uuid>.part` с проверкой свободного места и no-follow защитой от symlink/junction/reparse points, возобновление использует строгие `ETag`/`Last-Modified` и `Content-Range`, а проверенные файлы публикуются в `cache/artifacts/sha256/` с LRU-лимитом.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- PRE-04. Добавлены Quality Gates Q1–Q3, проверки конфигураций и секретов, Infrastructure CI и условия активации пяти будущих workflows. Подтверждены локальные команды и распространение ошибок.
- PRE-05. Проверены среда, восстановление контекста, согласованность документации и безопасность репозитория. Подготовлена декомпозиция E00. Решение — GO WITH LIMITATIONS.
- MH-E00-01. Один Cargo crate и один React/Vite пакет с lockfiles. Первое окно Tauri выводит реальные данные `get_app_info`. Команда доступна локальному WebView главного окна. Применимые Rust и frontend рецепты, CI и тесты подключены.
- MH-E00-02. Обзор и сведения о приложении доступны из оболочки с темой ОС и клавиатурным фокусом. Введены безопасный `AppError` для Rust/TypeScript, tracing с correlation ID, общие состояния запроса и восстановление после ошибки React.
- MH-E00-03. Пройдена локальная приёмка Foundation. Повторно проверены workspace, locked/frozen зависимости, dev/release IPC, тесты и аудит. В Windows CI добавлены шаги аудита, записан профиль замеров.
- MH-E01-01. Добавлены системные пути, SQLite через SQLx, миграция таблицы `settings`, управляемый пул и безопасные ошибки инициализации.
- MH-E01-02. Добавлены SettingsService, типизированный IPC и сохранение темы Foundation. SQLite подтверждает запись до применения темы в React.
- MH-E01-03. Добавлены ограниченный реестр JobManager, состояния, прогресс, кооперативная отмена, типизированные IPC и события, асинхронное завершение задач при выходе.
- MH-E01-04. Добавлены встроенные словари ru/en, системный язык и ручной выбор. Settings Service сохраняет язык и тему в одной транзакции.
- MH-E01-05. Проверена интеграция оболочки, фоновых задач, SQLite и завершения приложения. E01 закрыт.
- MH-E02-01. Добавлен асинхронный контракт `ContentProvider` с нормализованными моделями, capabilities, ошибками, отменой и синтетическими фикстурами.
- MH-E02-02. Добавлен адаптер Modrinth API v2 с поиском, нормализацией, сетевыми ограничениями и HTTP-фикстурами.
- MH-E02-03. Добавлен адаптер CurseForge API v1, общий HTTP-транспорт, изолированные HTTP-тесты и отдельные live smoke. Modrinth подтверждён на реальном API.
- MH-E02-04. Добавлен LocalProvider с ограниченным чтением JAR/ZIP, хешами и нормализацией метаданных.
- MH-E02-05. Добавлена политика HTTP-кеша с условными запросами. Кеш в памяти разрешён для публичного Modrinth и отключён для CurseForge.
- MH-E02-06. Провайдеры приняты локально. Добавлена сквозная проверка изоляции отказов, исправлена блокировка недоступных файлов CurseForge.
- MH-E03-01. Каталог выполняет параллельный поиск, показывает результаты по мере готовности источников и отменяет устаревшие запросы.
- MH-E03-02. Добавлены фильтры, сортировка по источникам и независимое продолжение страниц без дублей и потери загруженных карточек.
- MH-E03-03. Введены сетка, компактный список, таблица, виртуализация и восстановление позиции по ID проекта.
- MH-E03-04. Добавлены нормализация запроса и детерминированное ранжирование страниц по релевантности.
- MH-E03-05. Приняты сквозные сценарии поиска, фильтрации, пагинации и сохранения состояния каталога в Windows.
- MH-E04-01. Введены каноническая идентичность, пары исходных проектов и контракт доказательств. Подтверждена live-проверка CurseForge.
- MH-E04-02. Добавлен временный индекс кандидатов с причинами отбора и явным переполнением.
- MH-E04-03. Добавлена детерминированная оценка пары с объяснениями и пересмотром при противоречиях.
- MH-E04-04. Добавлено ограниченное SQLite-хранение разрешённых локальных решений с инвалидацией по отпечатку, версии, политике и TTL.
- MH-E04-05. Каталог применяет подтверждённые парные решения в памяти. Grid, list и table сохраняют первый слот пары, ссылки на исходные проекты и scroll anchor при объединении и разделении.
- MH-E05-01. Каталог открывает лениво загружаемую страницу проекта. Модель просмотра отделена от страницы. Rust изолирует исходные версии и файлы, отменяет предыдущий просмотр по UUID и ограничивает ответы рамками активного источника. React восстанавливает выдачу при возврате.

- MH-E05-02. Обзор показывает полное описание, участников, метаданные и ссылки. Исходные версии, файлы, changelog и связи загружаются раздельно. При переключении источника сохраняются вкладка и выбор.
- MH-E06-01. Rust сохраняет область проекта, версии и файла, исходные идентификаторы, тип связи, статус и происхождение доказательства. Канонический ключ использует подтверждённое членство Matching Engine. Project Details возвращает объявленные связи в прежнем формате.
- MH-E06-02. Оценки существования и типа учитывают конфликт и область данных. Обнаружение EN/RU опирается на ограниченный индекс уже загруженных кандидатов. Обратные связи с подтверждённым типом сохраняют ссылку на исходное наблюдение в памяти поиска.

- MH-E06-03. ContentProvider предоставляет снимки версий с файлами и декларациями. Resolver связывает подтверждённые обязательные цели, согласует общие файлы, обнаруживает циклы и сохраняет условия конфликтов и причины неполноты.
- MH-E06-04. Compatibility Engine проверяет область проекта, версии и файла, окружение и ограничения загрузчиков. Resolver согласует входящие требования и сохраняет закрепления, причины и пути транзитивных конфликтов.
- MH-E06-05. Resolver формирует неизменяемый `InstallPlan` из того же снимка метаданных. План сохраняет исходные ID, происхождение и причины, различает три состояния и считает общие файлы один раз. [Контракт](ARCHITECTURE.md#предпросмотр-плана-установки)
- MH-E06-06. Введены `InstallationPolicy`, `ChannelPolicy`, `RelationshipChoice`, разрешённые ручные маршруты CurseForge (`FileAction::Manual`, `ManualDownload`, `ManualReason`) и ограниченный поиск проверенных альтернатив `Alternative` / `AlternativeSearch` без обращений к исключённым источникам и без подмены неподтверждённой идентичности. Коммит `4d6e7d2`. [Контракт](ARCHITECTURE.md#предпросмотр-плана-установки)
- MH-E06-07. Расширены `InstallPlan` и `Resolver::preview_installation` / `preview_reconciliation` для сверки со снимком lockfile и профиля (`Inputs.installed`, `InstalledSnapshot`, `InstalledRecord`, `PinMode`, `InstalledOrigin`). Реализованы классификация 9 видов действий, семантическое сравнение версий без лексикографического fallback (`compare_versions` / `VersionOrder`), защита закреплений и пользовательских/неотслеживаемых/неизвестных/локально изменённых файлов, fixed-point проверка прямых и транзитивных обратных зависимостей с `ReverseDependencyCoverage`, предложения сирот без автоудаления и контракт актуальности/подтверждений (`FreshnessSnapshot`, `ConfirmationToken`, `verify_freshness`, `verify_executable`). [Контракт](ARCHITECTURE.md#предпросмотр-плана-установки)
- MH-E06-08. Восстановлен инструментарий (`PowerShell 7.6.9`, `pnpm 11.25.0`, `just`). Подключён типизированный read-only IPC (`preview_installation`, `cancel_installation_preview`, `verify_preview_freshness`) поверх `PreviewService`, `JobManager`, `Resolver::preview_reconciliation` и `AppError`. Реализованы отдельная модель состояния черновика (`draft-preview.ts`) и компактная панель предпросмотра (`InstallationPreviewPanel.tsx`) с поддержкой RU/EN, светлой/тёмной тем, минимальной ширины `480×420`, целевых каталогов по типу контента и выбора мира для датапаков, без побочных эффектов в БД/lockfile/ФС. Проведена итоговая приёмка E06. [Отчёт](SETUP_REPORT.md#mh-e06-08)
- MH-E07-01. Декомпозирован этап E07 (`MH-E07-01`–`MH-E07-09`). Реализованы доменная модель `modhub::profiles` (машина состояний, валидация, `ProfileLockRegistry`), SQLite-миграция `0003_profiles.sql` (`STRICT` + `CHECK`), безопасная изоляция каталогов `profiles/<uuid>` в `AppPaths` (no-follow копирование/удаление с общим бюджетом и защитой от symlink/junction/reparse points), `ProfileService` (CRUD, клонирование с явными флагами `worlds`/`config`/`screenshots`, архивирование/восстановление, безопасное двухфазное удаление) и 8 команд IPC для окна `main` с TypeScript-адаптером `src/shared/ipc/profiles.ts`. [Отчёт](SETUP_REPORT.md#mh-e07-01)
- MH-E07-02. Реализованы долговечный черновик (`modhub::drafts`, миграция `0004_drafts.sql`, `DraftService` без сохранения запрещённых метаданных провайдеров, доказательств, секретов и подтверждений), версионированная модель `profile_lockfile` (`modhub::lockfile`, `profiles/<uuid>/lockfile.json`), расширение `LocalProvider::inspect_files` и пошаговые no-follow дескрипторы `cap_std::fs::Dir` в `AppPaths`, read-only `ProfileSnapshotService` с 6 классификациями контента (`managed`, `manual`, `untracked`, `locally_modified`, `missing`, `disabled`) по 4 типам (`mods`, `resourcepacks`, `shaderpacks`, `saves/<world>/datapacks`), детекция конкурентных изменений до/во время/после сканирования и планирования, интеграция реального `InstalledSnapshot` в `PreviewService` / `Resolver::preview_profile_reconciliation` с удалением недоверенного `installed_snapshot` из IPC, усиленный `InstallPlan::verify_executable`, 4 команды IPC (`get_build_draft`, `save_build_draft`, `delete_build_draft`, `get_profile_snapshot`) и клиент `src/shared/ipc/drafts.ts`. [Отчёт](SETUP_REPORT.md#mh-e07-02)
- MH-E07-03. Реализован Download Manager: доменная модель, машина состояний, политики URL/SSRF/перенаправлений и DTO Adaptive Spatial UI (`modhub::downloads`), миграция `0005_downloads.sql` (`downloads` и `artifact_cache`) и `storage::downloads::DownloadStore`, no-follow операции `staging/downloads/` и `cache/artifacts/sha256/` + проверка свободного места в `AppPaths`, оркестратор `downloads_manager::DownloadManager` поверх `JobManager` с `SafePublicDnsResolver`, потоковым скачиванием, безопасным Range/`If-Range`/ETag возобновлением, backoff+jitter+`Retry-After`, проверкой SHA-256/SHA-1/SHA-512 (с различением `VerifiedExpectedHash` и `LocalFingerprintOnly`), LRU-вытеснением кеша, восстановлением очереди и корректным завершением в `main.rs`, а также коды ошибок в `error.rs` / `app-error.ts` / `messages.ts`. [Отчёт](SETUP_REPORT.md#mh-e07-03)

## In progress

Активных срезов нет.

## Next recommended task

MH-E07-04. Реализовать журнал транзакционной установки и движок применения `InstallPlan` (`InstallPlan::verify_executable`, проверка свободного места, архивная безопасность, backup, durable install journal, согласованная фиксация ФС + SQLite + lockfile). [Очередь задач](TASKS.md#e07-профили-загрузки-и-транзакционные-установки)

## Architecture decisions

Приняты ADR 0001–0004. Оценка доказательств и обнаружение работают в Rust на уже загруженных данных. Обратный индекс ограничен поисковой операцией. Resolver возвращает ограниченный граф и оценки с сохранением области доказательства. Предпросмотр и сверка используют единый Resolver, проверку `allowed_sources` до I/O, политику каналов, канонические ручные маршруты CurseForge, явные `RelationshipChoice`, replay-проверку альтернатив, семантику версий загрузчика без лексикографического сравнения, защиту закреплений/пользовательских файлов, проверку обратных зависимостей и SHA-256 привязку актуальности плана и подейственных подтверждений к ревизии. Профили (`MH-E07-01`) хранятся в `STRICT`-таблице `profiles` с оптимистичной `revision`, управляются по изолированным каталогам `profiles/<uuid>/{game,meta}` через `AppPaths` с no-follow защитой от symlink/junction/reparse points, защищены per-profile блокировкой `ProfileLockRegistry` и запрещают прямую смену `game_version`/`loader` вне миграции профиля. Долговечные черновики (`MH-E07-02`) хранятся в `STRICT`-таблице `build_drafts` (`0004_drafts.sql`) строго без подтверждений, секретов и сырых метаданных провайдеров; `PreviewService` не принимает клиентский `installed_snapshot` по IPC, а формирует реальный `ProfileInstalledSnapshot` в Rust из `ProfileService`, `profiles/<uuid>/lockfile.json` и `LocalProvider::inspect_files` (с пошаговыми no-follow дескрипторами `cap_std::fs::Dir` и лимитами 256 файлов / 128 МиБ на файл / 512 МиБ суммарно, устранение которых через порционное сканирование запланировано на `MH-E07-06` / `E13`). Download Manager (`MH-E07-03`) разделяет загрузку в `staging/downloads/*.part` с публикацией в `cache/artifacts/sha256/` и будущую установку в профили (`MH-E07-04`), интегрирован в `JobManager` без конкурирующего планировщика, запрещает `Local`/`Manual`/`Blocked`/`Unknown` маршруты, проверяет DNS против SSRF до подключения, не сохраняет query-параметры в SQLite и различает `VerifiedExpectedHash` от `LocalFingerprintOnly`. [Менеджер загрузок](ARCHITECTURE.md#менеджер-загрузок-и-кеш-артефактов)

## Validation results

Выполнен полный `just quality-critical` с кодом 3 (все обязательные проверки пройдены; `e2e`, `cargo-deny` и `benchmark` — `DEFERRED`). Пройдены 219 Rust-тестов (153 lib + 66 main, 0 failed, включая апгрейд SQLite `[1, 2, 3, 4] → [1, 2, 3, 4, 5]`, 11 тестов на локальном TCP HTTP-сервере для Range/ETag/416/backoff/`Retry-After`/SSRF/redirect/хешей/кеша/LRU/диска/восстановления, тест корректного `shutdown_preserves_inflight_download_for_restart_recovery`, Windows NTFS junction и регрессии E06/MH-E07-01–02), release-замер потокового скачивания (`measure_streaming_download_memory_and_concurrency_overhead`: `488.23 мс` на `32 МиБ` при `+2 604 KiB` Working Set и `572.30 мс` на 4×`8 МиБ`), 56 Vitest-тестов (13 файлов, 0 failed), Clippy (`-D warnings`), ESLint (`--max-warnings 0`), `rustfmt`, Prettier, `tsc --noEmit`, `cargo check --locked`, сборка Vite и релизная сборка Windows x64, `verify`, `agent-check`, `actionlint`, Gitleaks, `cargo audit --file Cargo.lock` (0 уязвимостей, 4 предупреждения `unmaintained`) и `pnpm audit --audit-level high` (0 уязвимостей). Проведено независимое ревью Q3 (`security-reviewer`, `Model: inherit`), все 9 замечаний (3 High, 4 Medium, 2 Low) устранены и покрыты регрессионными тестами. [Отчёт MH-E07-03](SETUP_REPORT.md#mh-e07-03)

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. Для реестров в песочнице требуется разрешение сети. RustSec сохранил предупреждение `RUSTSEC-2026-0543` о `chrono 0.4.45` и показал предупреждения о `zbus_names`, `zvariant` и `zvariant_derive`. [Версии и advisory](KNOWN_ISSUES.md).

## Blockers

Доступ к CurseForge подтверждён в E05. Причина ранее наблюдавшегося HTTP 403 неизвестна. Положительное реальное межплатформенное объединение пока не подтверждено. Playwright E2E, cargo-deny, hosted CI и общий рецепт benchmark остаются отложенными. [Известные ограничения](KNOWN_ISSUES.md).

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).
- [Контракт IPC](API_CONTRACTS.md) и [запуск Foundation](DEVELOPMENT.md#запуск-foundation).

## Session handoff

Запусти `just context` или прочитай `docs/PROJECT_STATE.md` и `docs/TASKS.md`. Срез `MH-E07-03` завершён. Следующий срез — `MH-E07-04` (журнал транзакционной установки и движок применения `InstallPlan`: `verify_executable`, проверка свободного места, архивная безопасность, backup и согласованная фиксация ФС + SQLite + lockfile). [Индекс ТЗ](SPEC_INDEX.md)
