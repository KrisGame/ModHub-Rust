# Состояние ModHub

## Current stage

PRE-03 — агентная инфраструктура проекта.

## Current task

MH-P04-01 — автоматизировать проверки качества по отдельному заданию владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- Product scope. Исходники приложения, база, Tauri IPC и живые интеграции отсутствуют. Все продуктовые этапы запланированы.

## In progress

Активной реализации нет.

## Next recommended task

PRE-04, начать с MH-P04-01 по отдельному заданию владельца. Автоматизировать воспроизводимые проверки существующих файлов и описать условия подключения продуктовых проверок.

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Результаты проверок и SHA-256 ТЗ зафиксированы в [отчёте PRE-03](SETUP_REPORT.md#pre-03). Rust smoke относится к PRE-01. Тесты приложения начнутся после появления соответствующих манифестов.

## Known issues

Уже запущенный сеанс Codex может сохранять старое окружение Windows. Скрипт читает локальный профиль, а прямой вызов `just` требует актуального PATH или полного пути к бинарнику. Git в песочнице может видеть другого владельца. Используй процедуру для проверенной папки из [руководства](DEVELOPMENT.md#команды).

## Blockers

PRE-04 ожидает задания владельца. Состояние активации агентных возможностей и оставшиеся проверки указаны в [отчёте PRE-03](SETUP_REPORT.md#pre-03).

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь ID задачи и [результаты PRE-03](SETUP_REPORT.md#pre-03). Применяй [стратегию контекста](CONTEXT_STRATEGY.md).
