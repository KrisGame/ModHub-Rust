# Состояние ModHub

## Current stage

E01. Русская и английская локализации оболочки реализованы. Ожидается итоговая приёмка этапа.

## Current task

MH-E01-05 — итоговая приёмка E01 по отдельному заданию владельца.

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

## In progress

Активной реализации нет.

## Next recommended task

MH-E01-05 по отдельному заданию владельца. Провести итоговую приёмку E01. [Задачи E01](TASKS.md#e01-хранилище-и-оболочка).

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Применимые проверки Q2 прошли. WebView2 подтвердил обе локали при минимальном размере окна, сохранение языка и темы после перезапуска и сохранность обоих значений при сбое записи. [Результаты MH-E01-04](SETUP_REPORT.md#mh-e01-04).

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. Для реестров в песочнице требуется разрешение сети. Предупреждение RustSec `RUSTSEC-2026-0543` о неподдерживаемой транзитивной зависимости `chrono 0.4.45` остаётся открытым. [Результаты проверки](SETUP_REPORT.md#mh-e00-01).

## Blockers

Следующий срез требует отдельного задания владельца. Целевой репозиторий — `KrisGame/ModHub-Rust`, к нему уже привязан `origin`. Hosted CI этого среза и Playwright E2E остаются без результата. [План CI](CI.md).

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).
- [Контракт IPC](API_CONTRACTS.md) и [запуск Foundation](DEVELOPMENT.md#запуск-foundation).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь MH-E01-05, [индекс ТЗ](SPEC_INDEX.md), [контракты IPC](API_CONTRACTS.md) и [проверки локализации](SETUP_REPORT.md#mh-e01-04).
