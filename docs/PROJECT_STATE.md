# Состояние ModHub

## Current stage

E00 Foundation. MH-E00-01 завершён, последующие срезы ожидают отдельных заданий.

## Current task

MH-E00-02 — развить оболочку Foundation и общее представление ошибок по отдельному заданию владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- PRE-04. Добавлены Quality Gates Q1–Q3, проверки конфигураций и секретов, Infrastructure CI и условия активации пяти будущих workflows. Подтверждены локальные команды и распространение ошибок.
- PRE-05. Проверены среда, восстановление контекста, согласованность документации и безопасность репозитория. Подготовлена декомпозиция E00. Решение — GO WITH LIMITATIONS.
- MH-E00-01. Один Cargo crate и один React/Vite пакет с lockfiles. Первое окно Tauri выводит реальные данные `get_app_info`. Команда доступна локальному WebView главного окна. Применимые Rust и frontend рецепты, CI и тесты подключены.

## In progress

Активной реализации нет.

## Next recommended task

MH-E00-02 по отдельному заданию владельца. Довести оболочку и общее представление ошибок, сохранив проверенный контракт первой команды. [План E00](TASKS.md#e00-foundation).

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Подтверждены чистая frozen-установка, locked Cargo, применимые проверки Q2, тест доступа IPC и dev/release smoke в Windows WebView2. Q2 вернул 3 за счёт отложенного E2E. [Результаты MH-E00-01](SETUP_REPORT.md#mh-e00-01).

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. Для реестров в песочнице требуется разрешение сети. RustSec предупреждает о неподдерживаемой транзитивной зависимости `chrono 0.4.45`. [Результаты проверки](SETUP_REPORT.md#mh-e00-01).

## Blockers

Следующий срез требует отдельного задания владельца. Hosted CI и настройки GitHub ожидают remote. E2E, SQLite, провайдеры, игровые профили, auth и установка контента ожидают соответствующих этапов.

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).
- [Контракт IPC](API_CONTRACTS.md) и [запуск Foundation](DEVELOPMENT.md#запуск-foundation).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь MH-E00-02, [§26.1 ТЗ](../MODHUB_SPEC.md?plain=1#L688) и [результаты MH-E00-01](SETUP_REPORT.md#mh-e00-01).
