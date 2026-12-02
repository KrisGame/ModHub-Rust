# Состояние ModHub

## Current stage

PRE-02 — инфраструктура проекта.

## Current task

MH-P03-01 — определить проектные навыки после нового задания владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- Product scope. Исходники приложения, база, Tauri IPC и живые интеграции отсутствуют. Все продуктовые этапы запланированы.

## In progress

Активной реализации нет.

## Next recommended task

PRE-03, начать с MH-P03-01 по отдельному заданию владельца. Сверить минимальный набор навыков, затем проверить разрешённые MCP и делегирование.

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Набор проверок, результаты команд и SHA-256 исходной спецификации зафиксированы в [SETUP_REPORT.md](SETUP_REPORT.md). Rust smoke относится к PRE-01. Тесты приложения начнутся после появления соответствующих манифестов.

## Known issues

Уже запущенный сеанс Codex может сохранять старое окружение Windows. Скрипт читает локальный профиль, а прямой вызов `just` требует актуального PATH или полного пути к бинарнику. Git в песочнице может видеть другого владельца. Используй процедуру для проверенной папки из [руководства](DEVELOPMENT.md#команды).

## Blockers

Для первоначального коммита отсутствуют `user.name` и `user.email`. PRE-03 ожидает задания владельца.

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Начни с актуальной задачи из TASKS, открывай связанные разделы ТЗ через индекс. Прими во внимание [результаты PRE-02](SETUP_REPORT.md) и статус первоначального коммита.
