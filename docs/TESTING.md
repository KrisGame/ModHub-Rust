# Стратегия тестирования

В MH-E00-01 активны Rust-тест границы IPC и Vitest-тесты клиентского контракта. `just test-rust` и `just test-ui` запускают их отдельно. Нативный smoke подтверждает реальный обмен с Rust в WebView2. Остальная таблица описывает подключение уровней по мере появления компонентов. [Начальный контракт](API_CONTRACTS.md), [требования T01–T13](../MODHUB_SPEC.md?plain=1#L630).

| Вид | Назначение, область и инструмент | Размещение и команда | Критерий | Активация |
|---|---|---|---|---|
| Unit | Детерминированные правила и типы, Rust harness/Nextest и Vitest | Rust `#[cfg(test)]`, рядом с TS `*.test.ts`. `cargo nextest run --workspace --locked`, `pnpm test` | Пограничные, успешные и ошибочные входы дают ожидаемые значения | E00+ |
| Integration | Взаимодействие ядра, БД, сети и файлов на временных данных | `crates/*/tests/`, `cargo nextest run --workspace --locked` | Состояние согласовано после успеха, сбоя, повторного запуска и отмены | E01+ |
| Contract | Формы внешних ответов, IPC DTO, коды и пагинация, serde и локальный HTTP mock | `crates/*/tests/`, `tests/fixtures/`, `cargo nextest run --workspace --locked -E 'test(contract)'` | Декодирование известных форм, предсказуемая обработка неполных и неверных данных | E00 IPC, E02 API |
| Regression | Проверка реально наблюдавшегося дефекта в слое его причины | Рядом с затронутыми тестами, целевой фильтр Nextest, Vitest или Playwright | Сценарий воспроизводит исходный дефект и проходит после исправления | С первого дефекта |
| Database | SQLx/SQLite, пустая БД, upgrade с поддерживаемой схемы, FTS5, rollback | `crates/*/tests/`, `cargo nextest run --workspace --locked -E 'test(database)'` | Схема и данные соответствуют контракту, отсутствуют частично применённые записи | E01 |
| IPC | Rust DTO/handlers и exchange в desktop smoke | `crates/*/tests/`, `tests/desktop/`, `cargo nextest run --workspace --locked -E 'test(ipc)'` и desktop smoke | Совпадают типы, сериализация, ошибки, права и состояние реального ядра | E00 |
| Component | React Testing Library, Vitest, DOM и пользовательские события | В TS-модуле `*.test.tsx`, `pnpm test` | Действия по роли/имени и фокус, ожидаемые состояния загрузки и отказа | E00–E01 |
| E2E | Playwright, путь пользователя с явным test bridge | `tests/e2e/`, `pnpm exec playwright test` | Поведение и данные после перехода, ошибки и повтора совпадают с T01–T13 | E01+ |
| Native desktop | Реальный WebView и IPC, платформенный WebDriver или ручной smoke | `tests/desktop/`, будущий `pnpm test:desktop` или протокол зафиксированных шагов | Окно запускается, IPC и системные операции выполняются в изолированном профиле | E00 smoke, автоматизация после пилота |
| Visual regression | Playwright screenshots и ручной аудит | `tests/e2e/` и platform-specific baseline, `pnpm exec playwright test --grep @visual` | Изменения укладываются в проверенные допуски или осознанно одобрены | E01+ |
| Accessibility | axe-core в Playwright, клавиатура и ручная проверка | `tests/e2e/`, `pnpm exec playwright test --grep @a11y` | Нет нарушений согласованного набора правил, сценарий доступен с клавиатуры | E01+ |
| Performance | Criterion, tracing, React Profiler, системные метрики | `crates/*/benches/`, `cargo bench --workspace --locked`, [протокол замеров](PERFORMANCE.md) | Зафиксированы повторяемые замеры и объяснены отклонения от бюджета | E00/E02 baseline, E13 gate |
| Security | Права IPC, файловые границы, логи, архивы, auth и updater | Rust integration и desktop, `cargo nextest run --workspace --locked -E 'test(security)'`, `just secrets-check` | Отклонение небезопасного ввода, отсутствие записи и утечки, сохранение целостности | Gitleaks PRE-04, приложение E00+ |

### Rust

Для хранилища запускай `cargo test --workspace --locked storage::tests`. Тесты используют отдельный временный корень и проверяют чистую миграцию, повторное и параллельное открытие, ограничения схемы, ошибки каталога и файла базы, откат и контрольную сумму. Миграция из `tests/fixtures/storage/` используется только для проверки отказа.

Для нативного smoke передай `tauri dev --config` временный JSON с `app.appDirectoriesOverride`, указывающим на изолированный каталог. Профиль WebView2 также должен быть временным. Прогоны перезапуска используют один и тот же тестовый корень SQLite.

Для настроек запускай `cargo test --workspace --locked settings` и `just test-ui`. Rust проверяет defaults, повторное открытие, повреждённый JSON, неизвестные значения, конкурентную запись и сбой commit через отложенный внешний ключ. IPC-тест проверяет форму аргументов и локальный доступ окна `main`. В нативном окне проверь применение темы, её сохранение после перезапуска и сохранение прежней темы при отказе записи.

Для примитивов фоновых задач запускай `cargo test --workspace --locked jobs` и `just test-ui`. Тесты запускают изолированные Tokio futures и проверяют состояния, ошибку и панику, частоту событий, конкуренцию, гонку отмены с завершением, ограничение истории и освобождение ресурсов. Tauri mock проверяет реальные обработчики и их ACL. Нативный smoke использует пустой реестр, проверяет подписку и отписку, команды IPC и штатный выход приложения.

Для локализации `just test-ui` проверяет паритет словарей, системные предпочтения, fallback и `Intl`. Rust проверяет совместимость старых запросов сохранения, валидацию языка и откат общих настроек. В изолированном нативном окне проверь обе локали при минимальном размере, перезапуск и ошибку сохранения.

`cargo test --workspace --locked providers` использует синтетические нормализованные фикстуры в `tests/fixtures/providers/`. Они проверяют форму общего контракта и сохранение исходных полей. Recorded HTTP-фикстуры относятся к тестам конкретных адаптеров.

Для Modrinth запусти `cargo test --workspace --locked providers::modrinth`. Сервер на loopback отдаёт синтетические ответы по форме API v2 и проверяет, какие запросы фактически отправляет адаптер. Live smoke требует отдельного разрешения.

Для CurseForge запусти `cargo test --workspace --locked providers::curseforge`. Синтетические ответы воспроизводят API v1. Тесты сверяют запросы к loopback, включая безопасный отказ при HTTP-перенаправлении. Отдельные ignored-тесты реального API описаны в [инструкции разработчика](DEVELOPMENT.md#локальная-проверка-curseforge).

Для LocalProvider запусти `cargo test --workspace --locked providers::local`. Тесты создают синтетические файлы и отдельные каталоги. Проверки включают смешанные метаданные, повреждённые архивы, лимиты, обход путей, хеши, отмену и сохранность исходных файлов.

На E00 используй `cargo fmt --all -- --check`, `cargo check --workspace --locked` и `cargo clippy --workspace --all-targets --locked -- -D warnings`. Platform features выбирай по целевому раннеру. Новые группы lint требуют обоснования. `cargo test --workspace --locked` доступен для обычного запуска. В CI используй Nextest и отдельный `cargo test --workspace --locked --doc` для doctests. Для Nextest на ноутбуке передавай `--test-threads 2` через команду или его профиль. [Cargo](https://doc.rust-lang.org/cargo/commands/cargo-test.html), [Nextest](https://nexte.st/docs/running/).

### Frontend

Проверенная локальная база — Node 26.13.1 и pnpm 11.25.0. Эта версия pnpm требует Node ≥22.13. На E00 выбери совместимые версии Vite/Vitest/ESLint/Playwright по требованиям к Node, закрепи версии менеджера и lockfile. CI инфраструктуры использует ветку Node 24. [Запись pnpm 11.25.0](https://registry.npmjs.org/pnpm/11.25.0).

- Включи `strict` в tsconfig; входы IPC и внешних данных валидируй, используй `unknown` на неизвестной границе. `pnpm typecheck` запускает TypeScript без emit. [TSConfig](https://www.typescriptlang.org/tsconfig/strict.html).
- Используй ESLint flat config и совместимую конфигурацию typescript-eslint. Через `no-restricted-imports` закрепи запрет обхода публичных entry points фич и импорта инфраструктуры из UI. Внешние, внутренние и относительные импорты группируй. Общий компонент зависит от общих примитивов, feature-компонент может зависеть от своего публичного API и общего слоя. Проверь отрицательным примером при активации. [ESLint](https://eslint.org/docs/latest/use/configure/configuration-files), [typescript-eslint](https://typescript-eslint.io/getting-started/).
- Prettier управляет форматированием TS/TSX и конфигов UI, включая LF и отступ 2 пробела. Запускай `pnpm format:check` в CI и отдельный write script по необходимости. Исключи ТЗ и генерируемые файлы. [Prettier](https://prettier.io/docs/options).
- Vitest запускается однократно через `vitest run`. React Testing Library выбирает элементы по роли и доступному имени. Управляй временем и ответами на границе запроса. Для loading, empty, error, partial, success, retries и устаревших ответов проверяй доступные действия и конечное видимое состояние. [Vitest](https://vitest.dev/guide/), [Testing Library](https://testing-library.com/docs/react-testing-library/intro/).
- Mock bridge инъецируется только в явно отмеченном тестовом режиме. Запрещены скрытые fallback-данные при отказе реального IPC. Playwright и axe проверяют браузерный UI. [UI-протокол](UI_TESTING.md).

## Матрица покрытия

| Этап и область | Обязательные сценарии | Уровни |
|---|---|---|
| E00–E01 IPC и storage | Сериализация, стабильные коды ошибок, сохранение при рестарте, миграция SQLite с предыдущей схемы и чистое создание, повреждённый кеш | Contract, database, desktop |
| E02 провайдеры | Страничные cursor/offset, конец и дубликаты выдачи, неполные метаданные, 429/timeout, отмена сетевой операции, один источник недоступен | Unit, HTTP contract, integration |
| E03–E05 каталог и matching | Точный EMI и JEI, правильный первый результат, агрегирование одинаковых проектов с provenance, одноимённые несвязанные проекты остаются раздельными, возврат к позиции и фильтрам | Unit, regression, browser E2E |
| E06 зависимости | Транзитивные и общие узлы, циклы, конфликт диапазонов, optional/incompatible, Minecraft/loader/Java, детерминированный план | Unit, contract, integration |
| E07 установки | Целостность артефакта, отмена, нехватка места, безопасная распаковка, сбой после каждого перехода журнала, повторное восстановление | Integration, security, desktop |
| E08 импорт и обновления сборок | Roundtrip manifest/lockfile, pinned и добавленные пользователем моды, сохранённые конфиги и миры, rollback и повтор | Contract, integration, regression |
| E09–E12 engine и аккаунты | Схемы manifest/loader, целостность runtime, разрешённый Microsoft login/refresh/ownership/logout, редактирование логов, запуск/остановка на заявленной матрице | Contract, desktop, security, разрешённый live |
| E13 релиз и производительность | Чистая установка, проверка подписей, сохранение данных при upgrade/uninstall, профили с 1000+ записей, матрица ОС и UI | Desktop, performance, accessibility, security |

Фильтры выбирай по реальным именам. Проверка с нулём найденных тестов не засчитывается. Для live-проверок выделяй отдельный opt-in сценарий и используй только разрешённые учётные данные вне логов и CI для PR.

## Изолированные данные

Будущие каталоги в `tests/fixtures/`

- `providers/modrinth/`, `providers/curseforge/` — минимальные схемы ответов, страницы, неполные поля и отказ одного источника.
- `minecraft/manifests/`, `minecraft/loaders/` — manifests и loader metadata.
- `dependencies/graphs/`, `modpacks/manifests/`, `modpacks/lockfiles/` — графы, версии и ожидаемые соглашения импорта.
- `files/`, `archives/corrupt/` — небольшие синтетические файлы. Создавай граничные архивы в тесте, если бинарник можно заменить компактным генератором.
- `failures/network/`, `failures/database/` — описания задержки, отмены, ошибок соединения и fault injection хранилища.

Для фикстуры указывай схему/версию, источник или генератор и лицензию при заимствовании. Тест копирует необходимые данные в отдельный временный корень и удаляет только его после завершения. Изменяемые SQLite, профили, staged files и кеши принадлежат конкретному тесту. Локальный mock-сервер слушает loopback на выделенном порту, возвращает управляемые ответы и завершается с тестом. CI выполняет эту матрицу без внешних игровых API. Используй синтетические или разрешённые минимальные данные без реальных профилей, миров, токенов, крупных бинарников и файлов с неясными правами.
