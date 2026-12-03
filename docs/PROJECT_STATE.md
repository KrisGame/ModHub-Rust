# Состояние ModHub

## Current stage

E02 принят локально. Первый сквозной поиск E03 реализован.

## Current task

MH-E03-01 завершён. MH-E03-02 ожидает отдельного задания владельца.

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

## In progress

Активной реализации нет.

## Next recommended task

MH-E03-02 по отдельному заданию владельца. Добавить фильтры, сортировку и пагинацию с учётом возможностей источников. [Задачи E03](TASKS.md#e03-каталог-и-поиск).

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

MH-E03-01 принят локально. Применимые проверки Q2 и нативный поиск Modrinth прошли. Playwright E2E и CurseForge live остаются отложенными. [Результаты MH-E03-01](SETUP_REPORT.md#mh-e03-01).

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. Для реестров в песочнице требуется разрешение сети. Предупреждение RustSec `RUSTSEC-2026-0543` о неподдерживаемой транзитивной зависимости `chrono 0.4.45` остаётся открытым. [Результаты проверки](SETUP_REPORT.md#mh-e00-01).

## Blockers

Следующий срез требует отдельного задания владельца. Live smoke CurseForge ждёт локального ключа. Playwright E2E, cargo-deny и hosted CI остаются отложенными. [Известные ограничения](KNOWN_ISSUES.md).

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).
- [Контракт IPC](API_CONTRACTS.md) и [запуск Foundation](DEVELOPMENT.md#запуск-foundation).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь MH-E03-02, [§6 ТЗ](../MODHUB_SPEC.md?plain=1#L258) и [контракт каталога](API_CONTRACTS.md#поиск-каталога).
