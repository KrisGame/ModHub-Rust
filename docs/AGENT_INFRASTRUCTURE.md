# Агентная инфраструктура

## Работа в Codex и Antigravity

Открывай корень ModHub в выбранном клиенте. Для продолжения задачи в другом клиенте открой тот же рабочий каталог и запусти `just context`. Незавершённые правки доступны в рабочем дереве, а границы среза, проверки и следующий шаг — в [состоянии проекта](PROJECT_STATE.md) и [очереди задач](TASKS.md). Перед переключением после значимого среза обнови оба файла.

| Возможность | Общий вход или настройка |
|---|---|
| Правила и навыки | Корневой [AGENTS.md](../AGENTS.md) и 22 [навыка](SKILLS_INDEX.md) в `.agents/skills/`. Можно назвать нужный навык обычным текстом. |
| Восемь ролей | Codex читает `.codex/agents/*.toml`, Antigravity — `.agents/agents/*.md`. Делегирование следует [рабочему процессу](AGENT_WORKFLOW.md) с одним активным дочерним агентом. |
| Документационные MCP | Оба клиента получают Context7 и OpenAI Developer Docs из [проектных конфигураций](MCP_SETUP.md). |
| Разработка и тесты | `just doctor`, `just bootstrap`, `just dev`, `just build`, `just test` и [quality gates](QUALITY_GATES.md) работают через терминал. Веб-проверки можно запускать через Playwright с тестовым стендом. Нативный Tauri и IPC проверяй через desktop-сценарий. |

Настройки Antigravity находятся на уровне проекта. Для их обнаружения достаточно открыть корень ModHub в новом чате. Проверь роли и навыки в Customizations, а серверы — в MCP Servers. Если в клиенте уже включён черновой плагин ModHub Workspace, отключи его для ModHub, чтобы избежать одноимённых ролей и MCP. [Обнаружение настроек Antigravity](https://antigravity.google/docs/customization-discovery/)

Источники определений ролей — `.codex/agents/*.toml`. После изменения роли запусти `python scripts/agent_check.py agent-sync` и включи обновлённые `.agents/agents/*.md` и `.agents/mcp_config.json` в тот же коммит. `just agent-check` проверяет согласованность обеих конфигураций и запускается в инфраструктурном CI. Для вызовов MCP и делегирования нужны доступные инструменты и разрешения конкретного сеанса. История чатов и настройки интерфейса хранятся в соответствующем клиенте.

## Настройки Codex

Проектные настройки PRE-03 рассчитаны на Codex Desktop 26.1123.12889.0 и поставляемый CLI 0.173.0-alpha.4.1. Фактические проверки конкретного сеанса приведены в [отчёте](SETUP_REPORT.md#pre-03).

## Форматы и обнаружение

| Возможность | Настройка ModHub |
|---|---|
| Skills | 22 каталога в `.agents/skills/` с `SKILL.md` и YAML-полями `name`, `description`. Codex читает метаданные при выборе, полный текст — при применении. Навыки могут выбираться автоматически или явно через `$имя-навыка`. |
| Области Skills | Codex сканирует `.agents/skills` от текущего каталога до корня репозитория, отдельно загружает пользовательские `~/.agents/skills`, системные и управляемые навыки. Одноимённые навыки автоматически не объединяются. |
| Субагенты | Отдельный TOML на роль в `.codex/agents/`. Поля `name`, `description`, `developer_instructions`. Личное размещение поддерживается в `~/.codex/agents/`. Модель и уровень рассуждений в проектных ролях наследуются. |
| Параллельность | `[agents]` задаёт `max_concurrent_threads_per_session = 1`. Ключ считает только открытые дочерние потоки, основной поток исключён. Роли и [регламент](AGENT_WORKFLOW.md) запрещают вложенное делегирование. |
| Запись и разрешения | Дочерние роли наследуют политику родителя. Официальный формат текущего Codex не даёт переопределить `sandbox_mode` в отдельной роли. Инструкции read-only задают поведение. Для технической изоляции запускай весь обзорный сеанс в режиме read-only. |
| MCP | Проект объявляет только HTTPS MCP для публичной документации. Состояние и политика запросов описаны в [MCP_SETUP.md](MCP_SETUP.md). |
| Браузер | Встроенная вкладка подходит для локального smoke, взаимодействия и снимков. Администрирование DevTools зависит от режима и политики сеанса. Результат web-теста не подтверждает нативный IPC. |

[Skills](https://learn.chatgpt.com/docs/build-skills) · [Субагенты](https://learn.chatgpt.com/docs/agent-configuration/subagents) · [Параметры Codex](https://learn.chatgpt.com/docs/config-file/config-reference) · [Браузер](https://learn.chatgpt.com/docs/browser)

## Приоритет настроек

Управляемые требования ограничивают доступные значения. Приоритет настроек сверху вниз — аргументы CLI, доверенные проектные слои от корня до CWD с приоритетом ближайшего, выбранный профиль, пользовательский конфиг, управляемые облачные значения, системные значения и встроенные defaults. Codex читает проектную `.codex/config.toml` только для доверенного проекта. У ModHub отсутствуют проектные переопределения песочницы, сети, моделей и подтверждений. [Основы конфигурации](https://learn.chatgpt.com/docs/config-file/config-basic) · [Проектные слои](https://learn.chatgpt.com/docs/config-file/config-advanced)

## Обновление сеанса

Для нового проекта начни новый чат из корня ModHub и проверь доступность project Skills и ролей. Skills обычно обнаруживаются автоматически. Если изменения не видны, перезапусти Codex. Для MCP подтверди обнаружение и реальный вызов в новом сеансе. Появление записи в конфиге подтверждает только настройку.

## Local Environments и действия

Local Environments настраиваются в Codex Desktop. Открой настройки приложения, выбери **Local Environments**, добавь окружение для корня ModHub. В разделе действий выбери **Add action**. В платформенно-специфичное поле Windows вставь команду из таблицы. Запускай действия с корнем репозитория как рабочей папкой. Прямой вызов PowerShell работает и без just в PATH. При ошибке принадлежности репозитория используй [процедуру для Git в песочнице](DEVELOPMENT.md#доступ-git-в-песочнице). Поле setup script оставь пустым.

| Действие | Команда |
|---|---|
| Doctor | `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command doctor` |
| Status | `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command status` |
| Context | `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command context` |
| Verify | `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command verify` |
| Agent Check | `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command agent-check` |

Для запуска и сборки можно добавить действия по тому же шаблону с `-Command dev` и `-Command build`. Рецепт `test` включает Rust и Vitest. E2E ожидает отдельного стенда. Файл окружения создаётся приложением через UI. [Local Environments](https://learn.chatgpt.com/docs/environments/local-environment)
