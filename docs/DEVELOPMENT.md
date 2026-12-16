# Работа над ModHub

1. Открой [AGENTS.md](../AGENTS.md), [состояние](PROJECT_STATE.md) и [задачи](TASKS.md). В [индексе ТЗ](SPEC_INDEX.md) найди относящиеся к задаче разделы.
2. Запусти `just doctor`, затем `just context`. Нужны PowerShell 7, Git, Node.js, pnpm, Rustup, Rust и Cargo. just даёт короткие команды. Подтверждённые версии системного этапа приведены в [отчёте](SETUP_REPORT.md).
3. До реализации уточни критерии, выбери [Quality Gate](QUALITY_GATES.md) и проверь [стандарты разработки](DEVELOPMENT_RULES.md). Запусти проверки выбранного уровня и затронутых компонентов.
4. Обнови состояние и задачи перед передачей работы. Записывай статус проверок и границы среза.

## Команды

| Команда | Действие |
|---|---|
| `just doctor` | Проверяет PowerShell, инструменты, диски и обязательные файлы. Отсутствие just допускает прямой запуск. |
| `just status` | Показывает этап, задачу, блокеры и Git porcelain status. |
| `just context` | Печатает текущий срез, блокеры, следующий шаг и пути к источникам контекста. |
| `pwsh -NoProfile -File ./scripts/modhub.ps1 -Command quality-critical -Brief` | Печатает краткий результат Q3, сохраняет полный вывод в `.modhub/check-logs/` и возвращает код проверки. Режим также доступен для отдельных проверок. |
| `just verify` | Проверяет обязательные файлы, синтаксис PowerShell, настройки, ссылки индекса и SHA-256 ТЗ. |
| `just bootstrap` | Установка frontend по frozen lockfile и `cargo fetch --locked`. |
| `just check` | Проверяет инфраструктуру, `cargo check --workspace --locked` и TypeScript. |
| `just agents` | Показывает восемь проектных определений ролей и их назначение. |
| `just skills` | Показывает каталог Skills и результаты структурной проверки. |
| `just agent-check` | Проверяет Skills, TOML, ссылки и признаки приватных данных локально. |
| `just lint` | Проверяет синтаксис PowerShell, Markdown-ссылки, YAML/TOML, Skills, роли, workflow через actionlint, Clippy и ESLint. |
| `just format` | Проверяет Git whitespace, форматирование инфраструктуры, rustfmt и Prettier без записи. |
| `just test` | Запускает `verify`, `agent-check`, `test-rust` и `test-ui`. |
| `just test-rust/test-ui` | Проверяет контракт и границу IPC через Cargo и Vitest. |
| `just e2e/benchmark` | DEFERRED до появления соответствующего стенда. |
| `just secrets-check` | Локальный Gitleaks на Git-видимых рабочих файлах, индексе и полной истории. |
| `just audit` | Gitleaks, RustSec и npm Audit. Политика cargo-deny остаётся DEFERRED. |
| `just quality/quality-quick` | Q1. `lint` и `format`. |
| `just quality-feature/quality-critical` | Q2 и Q3. Добавляют продуктовые проверки, а для Q3 также аудит и benchmark. |
| `just ci-check` | Инфраструктурный Q1 и проверка секретов. Эквивалент workflow. |
| `just dev` | Запускает Vite на loopback и нативное окно Tauri. |
| `just build` | Встраивает production frontend в релизный executable Tauri без сборки установщика. |

Коды завершения — `0` VERIFIED, `1` FAILED или BLOCKED, `2` полностью DEFERRED, `3` часть проверок прошла и часть DEFERRED. Сообщение команды указывает причину. Неподдерживаемые параметры PowerShell возвращают ошибку.

Три команды агентной инфраструктуры используют Python 3.11+ и его стандартную библиотеку. Они не запускают дочерних агентов и не обращаются к MCP. Для фактического состояния Codex см. [проектные настройки и быстрые действия](AGENT_INFRASTRUCTURE.md).

## Запуск Foundation

Для Windows x64 нужны MSVC C++ Build Tools, Windows SDK и WebView2. Версии Rust и pnpm закреплены в проекте. Сначала выполни `just bootstrap`, затем `just dev`. После `just build` запусти `./target/release/modhub.exe` из PowerShell. Если используется другой `CARGO_TARGET_DIR`, executable лежит в его каталоге `release`. Нативная release-сборка не требует Vite. Для сборки только web UI используй `pnpm run build`.

Если Rust 1.100.1 уже установлен под именем `stable-x86_64-pc-windows-msvc`, можно переиспользовать его в текущем PowerShell. После проверки через `rustc +stable --version` задай `$env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-msvc'`. При другой версии используй закреплённый toolchain из `rust-toolchain.toml`. После загрузки зависимостей можно проверить кеш через `cargo test --workspace --locked --offline`.

Прямой запуск из любой папки

```powershell
pwsh -NoProfile -File '<путь к репозиторию>/scripts/modhub.ps1' -Command verify
just --justfile '<путь к репозиторию>/justfile' context
```

Для команд, вызываемых через just, сам just должен быть доступен родительскому процессу. Если старый сеанс Codex ещё не подхватил пользовательский PATH, можно вызвать just по полному пути или вызвать PowerShell-скрипт напрямую. Скрипт читает локальный профиль и дополняет окружение только своего процесса. Для обычного pnpm вне скрипта можно передать `pnpm_config_store_dir` в текущей оболочке.

## Инструменты PRE-04

На Windows x64 установи Gitleaks, actionlint и YAML parser из корня проекта. Профиль CI использует Python 3.12 x64. Lock-файл Python включает также wheel для локального Python 3.14 x64.

```powershell
& ./scripts/install-quality-tools.ps1
python -m pip --isolated install --disable-pip-version-check --no-cache-dir --require-hashes --only-binary=:all: --target .modhub/quality/python -r scripts/quality-requirements.txt
```

Для будущих проверок с Cargo передай установщику `-Tool cargo-nextest,cargo-audit,cargo-deny`. Проверенные архивы берутся с официальных страниц релизов. Инструменты находятся в игнорируемом `.modhub/quality/bin`. Рецепты находят их автоматически. Для ручных команд Cargo добавь этот каталог в PATH текущей оболочки. Используй имеющиеся Rustup/Cargo homes. На иных платформах установи соответствующие официальные инструменты в PATH и PyYAML в выбранное окружение Python.

## Доступ Git в песочнице

Если Git в песочнице сообщает о другом владельце рабочей папки, выполняй Git-проверки от владельца репозитория или задай доверие только к этому известному репозиторию на время проверочной оболочки. Следующий фрагмент запускается из проверенного корня проекта в отдельном процессе PowerShell.

```powershell
$repo = (Get-Location).Path.Replace('\', '/')
$index = [int]$env:GIT_CONFIG_COUNT
[Environment]::SetEnvironmentVariable("GIT_CONFIG_KEY_$index", 'safe.directory', 'Process')
[Environment]::SetEnvironmentVariable("GIT_CONFIG_VALUE_$index", $repo, 'Process')
$env:GIT_CONFIG_COUNT = [string]($index + 1)
just verify
```

## Локальный профиль

Необязательный файл `.modhub/profile.psd1` содержит только параметры среды. Ключи `RustupHome`, `CargoHome`, `ToolsBin`, `PnpmStoreDir`, `PlaywrightBrowsersPath` принимают пути. Ключи `CargoBuildJobs`, `RustTestThreads`, `PlaywrightWorkers` принимают положительные целые числа. Указанные окружением значения имеют приоритет. См. [профиль ресурсов](RESOURCE_PROFILE.md).

## Запланированные места

| Путь | Этап и назначение |
|---|---|
| `.agents/skills/` | PRE-03, созданные [проектные Skills](SKILLS_INDEX.md) |
| `.codex/agents/` | PRE-03, проектные определения делегатов |
| `.codex/config.toml` | PRE-03, переносимая конфигурация Codex и [MCP](MCP_SETUP.md) |
| `.github/workflows/` | PRE-04 Infrastructure CI. Продуктовые проверки подключаются по [плану CI](CI.md) |
| `tests/fixtures/` | Тестовые этапы, синтетические или разрешённые минимальные данные |

Для локальных коммитов используй согласованную Git-идентификацию. Настраивай её с областью `--local`, если нужна отдельная идентификация для этого репозитория.
## Локальная проверка CurseForge

Предоставь официальный ключ, выданный для проекта, через переменную окружения процесса. В PowerShell 7 можно ввести его локально без отображения и без записи значения в историю команд. Запускай проверку из того же терминала с настроенным Rust. `.env.example` служит перечнем переменных. Реальный `.env` игнорируется Git, автоматической загрузки файла в этом срезе нет.

```powershell
try {
    $env:CURSEFORGE_API_KEY = Read-Host "CurseForge API key" -MaskInput
    cargo test --workspace --locked --test provider_live curseforge_live -- --ignored --nocapture
} finally {
    Remove-Item Env:CURSEFORGE_API_KEY -ErrorAction SilentlyContinue
}
```

Для отдельной проверки Modrinth используй `cargo test --workspace --locked --test provider_live modrinth_live -- --ignored --nocapture`. Обе проверки обращаются к официальным API только за метаданными. Для обычных тестов ключи не нужны.
