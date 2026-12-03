# Состояние ModHub

## Current stage

E00 Foundation принят локально. Следующий продуктовый этап — E01.

## Current task

MH-E01 — начать хранилище и оболочку по отдельному заданию владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- PRE-04. Добавлены Quality Gates Q1–Q3, проверки конфигураций и секретов, Infrastructure CI и условия активации пяти будущих workflows. Подтверждены локальные команды и распространение ошибок.
- PRE-05. Проверены среда, восстановление контекста, согласованность документации и безопасность репозитория. Подготовлена декомпозиция E00. Решение — GO WITH LIMITATIONS.
- MH-E00-01. Один Cargo crate и один React/Vite пакет с lockfiles. Первое окно Tauri выводит реальные данные `get_app_info`. Команда доступна локальному WebView главного окна. Применимые Rust и frontend рецепты, CI и тесты подключены.
- MH-E00-02. Обзор и сведения о приложении доступны из оболочки с темой ОС и клавиатурным фокусом. Введены безопасный `AppError` для Rust/TypeScript, tracing с correlation ID, общие состояния запроса и восстановление после ошибки React.
- MH-E00-03. Пройдена локальная приёмка Foundation. Повторно проверены workspace, locked/frozen зависимости, dev/release IPC, тесты и аудит. В Windows CI добавлены шаги аудита, записан профиль замеров.

## In progress

Активной реализации нет.

## Next recommended task

MH-E01 по отдельному заданию владельца. Начать с системного каталога данных и первой миграции SQLite для настроек. Подтвердить чистое создание схемы и сохранение значения между перезапусками на изолированном профиле. [Дорожная карта](ROADMAP.md#продуктовые-этапы).

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

На исходниках `8c42cf9` подтверждены применимые проверки Q2 и целевые проверки безопасности. Чистый frozen frontend build совпал побайтно с использованными release-ресурсами. Проверены нативные dev/release запуски с фактическим IPC. [Результаты MH-E00-03](SETUP_REPORT.md#mh-e00-03).

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. Для реестров в песочнице требуется разрешение сети. Предупреждение RustSec `RUSTSEC-2026-0543` о неподдерживаемой транзитивной зависимости `chrono 0.4.45` остаётся открытым. [Результаты проверки](SETUP_REPORT.md#mh-e00-01).

## Blockers

Следующий срез требует отдельного задания владельца. Hosted CI для проверенного коммита не обнаружен. Адрес `KrisGame/ModHub` и текущий `origin` (`KrisGame/ModHub-Rust`) имеют разные вершины main. E2E и продуктовые модули ожидают соответствующих этапов. [Проверка GitHub](CI.md#условия-активации).

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).
- [Контракт IPC](API_CONTRACTS.md) и [запуск Foundation](DEVELOPMENT.md#запуск-foundation).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь MH-E01, [§4 ТЗ](../MODHUB_SPEC.md?plain=1#L182), [ADR о хранении](adr/0004-local-storage.md) и [приёмку Foundation](SETUP_REPORT.md#mh-e00-03).
