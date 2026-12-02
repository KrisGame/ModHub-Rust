# Состояние ModHub

## Current stage

PRE-05 завершён. Следующий продуктовый этап — E00 Foundation.

## Current task

MH-E00-01 — собрать воспроизводимый workspace и запустить первое нативное окно после отдельного задания владельца.

## Completed

- PRE-00 и PRE-01. Диагностика, Rust/MSVC, Node/pnpm и портативные CLI подготовлены. Автономный Rust smoke прошёл.
- PRE-02. Локальный Git `main`, регламент агента, карта ТЗ, ADR, стандарты, профиль ресурсов и команды разработчика подготовлены.
- PRE-03. Добавлены 22 Skills, восемь ролей, конфигурация Codex и документационных MCP, команды агентной инфраструктуры. Первоначальный коммит PRE-02 создан.
- PRE-04. Добавлены Quality Gates Q1–Q3, проверки конфигураций и секретов, Infrastructure CI и условия активации пяти будущих workflows. Подтверждены локальные команды и распространение ошибок.
- PRE-05. Проверены среда, восстановление контекста, согласованность документации и безопасность репозитория. Подготовлена декомпозиция E00. Решение — GO WITH LIMITATIONS.
- Product scope. Исходники приложения, база, Tauri IPC и живые интеграции отсутствуют. Все продуктовые этапы запланированы.

## In progress

Активной реализации нет.

## Next recommended task

MH-E00-01 по отдельному заданию владельца. Подтвердить совместимый набор стабильных версий и собрать первое окно Tauri на Windows x64. [План E00](TASKS.md#e00-foundation).

## Architecture decisions

Приняты ADR 0001–0004 о стеке, новом проекте, модулях и локальном хранении. [Индекс ADR](adr/README.md)

## Validation results

Подтверждены MSVC linking smoke, SDK, наличие WebView2, QOL, Quality Gates, Gitleaks и SHA-256 ТЗ. Чистая установка продуктовых зависимостей и Tauri smoke ждут E00. [Отчёт PRE-05](SETUP_REPORT.md#pre-05).

## Known issues

Локальный профиль задаёт Rustup/Cargo, кеши и лимиты. В старом сеансе для `just` может потребоваться полный путь. Доступ к официальным реестрам в песочнице требует разрешения сети. Если Git сообщает о другом владельце папки, используй [процедуру для Git в песочнице](DEVELOPMENT.md#доступ-git-в-песочнице).

## Blockers

Технических блокеров для начала локального E00 не выявлено. Старт требует отдельного задания владельца. Hosted CI и настройки GitHub ожидают remote.

## Relevant files

- [AGENTS.md](../AGENTS.md), [TASKS.md](TASKS.md), [SPEC_INDEX.md](SPEC_INDEX.md) и [ROADMAP.md](ROADMAP.md).
- [ARCHITECTURE.md](ARCHITECTURE.md), [ADR](adr/README.md), [DEVELOPMENT.md](DEVELOPMENT.md) и [RESOURCE_PROFILE.md](RESOURCE_PROFILE.md).
- [AGENT_INFRASTRUCTURE.md](AGENT_INFRASTRUCTURE.md), [SKILLS_INDEX.md](SKILLS_INDEX.md) и [MCP_SETUP.md](MCP_SETUP.md).
- [QUALITY_GATES.md](QUALITY_GATES.md), [TESTING.md](TESTING.md), [CI.md](CI.md) и [SECURITY_ENGINEERING.md](SECURITY_ENGINEERING.md).

## Session handoff

Запусти `just context` или PowerShell-эквивалент. Сверь MH-E00-01, [§26.1 ТЗ](../MODHUB_SPEC.md?plain=1#L688) и [результаты PRE-05](SETUP_REPORT.md#pre-05).
