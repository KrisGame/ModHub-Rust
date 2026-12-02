# Состояние ModHub

## Current stage

PRE-04 — инфраструктура контроля качества завершена.

## Current task

MH-P05-01 — проверить готовность среды к E00 по отдельному заданию владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- PRE-04. Добавлены Quality Gates Q1–Q3, проверки конфигураций и секретов, Infrastructure CI и условия активации пяти будущих workflows. Подтверждены локальные команды и распространение ошибок.
- Product scope. Исходники приложения, база, Tauri IPC и живые интеграции отсутствуют. Все продуктовые этапы запланированы.

## In progress

Активной реализации нет.

## Next recommended task

PRE-05 по отдельному заданию владельца. Подтвердить prerequisites E00, ресурсы и пути активации продуктовых проверок.

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Результаты `ci-check`, QOL, независимого ревью и SHA-256 ТЗ зафиксированы в [отчёте PRE-04](SETUP_REPORT.md#pre-04). Rust smoke относится к PRE-01. Тесты приложения начнутся после появления соответствующих компонентов.

## Known issues

Уже запущенный сеанс Codex может сохранять старое окружение Windows. Скрипт читает локальный профиль, а прямой вызов `just` требует актуального PATH или полного пути к бинарнику. Git в песочнице может видеть другого владельца. Используй процедуру для проверенной папки из [руководства](DEVELOPMENT.md#команды).

## Blockers

PRE-05 ожидает отдельного задания владельца. Hosted CI и настройки GitHub ожидают remote. Продуктовые проверки ожидают своих этапов.

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь ID задачи и [результаты PRE-04](SETUP_REPORT.md#pre-04). Применяй [стратегию контекста](CONTEXT_STRATEGY.md).
