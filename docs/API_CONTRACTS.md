# Контракты IPC

LocalProvider используется внутри Rust через `ContentProvider`. Новых команд IPC нет. Ошибки чтения, небезопасного архива и превышения лимита отображаются через `LOCAL_READ_FAILED`, `UNSAFE_ARCHIVE` и `LOCAL_LIMIT_EXCEEDED`. Повреждённые форматы используют существующий `PROVIDER_INVALID_RESPONSE`. AppError не передаёт пути и содержимое файлов.

CurseForge использует общий `ContentProvider` без дополнительных команд IPC. Отсутствие ключа даёт `Disabled`, недействительное значение или HTTP 401 — `Unauthorized`, HTTP 403 — `Forbidden`. В AppError используются `PROVIDER_DISABLED` и `PROVIDER_ACCESS_DENIED`. Ключ, текст ответа и заголовки не входят в провайдерскую ошибку.

Адаптер Modrinth возвращает существующие `SourceError` и `AppError`. Ответы 401/403/404/410, 429, таймаут, отмена и некорректный ответ различаются в Rust. Внутренние ошибки Reqwest и тела ошибочных ответов остаются внутри адаптера. Команды и разрешения IPC для источника появятся вместе с вызывающим сценарием.

Контракт `ContentProvider` действует внутри Rust. Описание находится в [архитектуре провайдеров](ARCHITECTURE.md#контракт-провайдеров). Коды `PROVIDER_*` используют общий конверт AppError. Отказ доступа покрывает ошибки аутентификации и запрет источника, недоступность — временный сбой и таймаут. `Retry-After` остаётся типизированным значением внутри Rust, повтор после rate limit должен учитывать указание источника. Клиент локализует сообщения по стабильному ключу. IPC-команды для провайдеров появятся в срезах, которые используют этот контракт.

## get_app_info

Команда принимает пустой объект JSON, который Tauri отправляет при вызове без аргументов. Она доступна локальному WebView главного окна с меткой `main`. Tauri генерирует разрешение `allow-get-app-info` через AppManifest в `build.rs`.

| Поле | Тип | Источник |
|---|---|---|
| `name` | string | Название из Tauri PackageInfo |
| `version` | string | Версия приложения из Tauri PackageInfo |
| `platform` | string | Rust `std::env::consts::OS`, например `windows` |
| `architecture` | string | Rust `std::env::consts::ARCH`, например `x86_64` |

Rust сериализует DTO через Serde. Клиент проверяет поля перед передачей результата в React. Форма успешного ответа сохранена.

## AppError

| Поле | Тип и назначение |
|---|---|
| `code` | Стабильный код для обработки, независимо от языка |
| `message_key` | Ключ из словаря сообщений клиента |
| `params` | Объект разрешённых параметров. В текущем контракте пустой |
| `retryable` | Доступность ручного повтора |
| `correlation_id` | `ipc-N` для события в текущем процессе Rust. Клиентские ошибки используют `null` |

Rust возвращает `INVALID_REQUEST` и `error.invalid_request` для лишних аргументов или неверной формы. Повтор для такого отказа недоступен. Tracing отправляет в stderr безопасное событие с именем команды, кодом и тем же идентификатором. В журнал и DTO не попадают поля запроса, сообщения фреймворка и пути.

Адаптер TypeScript проверяет весь набор разрешённых полей `AppError` и создаёт новый объект. Неизвестный отказ транспорта отображается как `IPC_UNAVAILABLE`. Для чтения `get_app_info` можно повторить запрос. Ответ с неверной формой отображается как `INVALID_APP_INFO` без повтора. Ошибка React использует `UI_FAILURE` с действием для восстановления содержимого. Текст берётся из словаря клиента. React пишет в консоль только известный код.

Тест Rust вызывает тот же обработчик, проверяет форму отказа и политику Tauri для `main` и `other`. Vitest проверяет успешный ответ и нормализацию ошибочных ответов. Нативный smoke отдельно проверяет WebView, отказ и повтор. [Контракт Tauri](https://v2.tauri.app/security/capabilities/).

## Инициализация хранилища

Инициализация использует тот же Rust `AppError` с кодами `PATH_INVALID`, `STORAGE_UNAVAILABLE` и `STORAGE_MIGRATION_FAILED`. Ошибки содержат пустые `params` и идентификатор корреляции. В журнал пишутся код и стадия без локального пути и текста SQLite. Результат остаётся в нативном состоянии, поэтому доступность хранилища не меняет ответ или разрешения `get_app_info`.

## Настройки

| Команда | Аргументы | Результат | Разрешение |
|---|---|---|---|
| `get_settings` | `{}` | `{ "theme": "system", "language": "system" }` или сохранённые значения | `allow-get-settings` |
| `save_settings` | `{ "settings": { "theme": "dark", "language": "ru" } }` | Подтверждённый снимок настроек | `allow-save-settings` |

Обе команды доступны локальному WebView окна `main`. Rust принимает темы `system`, `light`, `dark`. Пропущенные поля, лишние поля и неверные типы дают `INVALID_REQUEST`. Вызовы с удалённого origin и из других окон отклоняет Tauri. Оба контракта возвращают безопасный `AppError` при недоступном хранилище.

Допустимые значения языка — `system`, `ru`, `en`. Запросы со старым набором полей могут опустить `language`, чтобы сохранить прежнее значение. Явное `null` отклоняется. Тема и язык записываются атомарно. Отсутствующая строка темы возвращает `system`. Повреждённая тема даёт `SETTINGS_INVALID`. Отсутствующий или недопустимый сохранённый язык разрешается в `system` при чтении, строка остаётся в базе до явной замены. Сбой чтения даёт `SETTINGS_READ_FAILED` с ручным повтором. Сбой записи или commit даёт `SETTINGS_WRITE_FAILED`. React применяет настройки и сообщает об успехе после подтверждения транзакции. [Транзакции SQLite](https://www.sqlite.org/lang_transaction.html).

## Фоновые задачи

| Команда | Аргументы | Результат |
|---|---|---|
| `list_jobs` | `{}` | `{ sequence, jobs }`, полный снимок активных и последних завершённых |
| `get_job` | `{ jobId }` | `JobSnapshot` |
| `cancel_job` | `{ jobId }` | `requested`, `already_requested` или `already_finished` |

Доступ имеет локальный WebView окна `main`. Rust запускает задачи внутри приложения и выдаёт UUID v4. Некорректный запрос даёт `INVALID_REQUEST`, отсутствующий или вытесненный идентификатор даёт `JOB_NOT_FOUND`. Снимок содержит `id`, `started_at`, `updated_at`, `state` и `progress`. Время передаётся в миллисекундах Unix. `state.status` принимает `running`, `cancelling`, `succeeded`, `failed` или `cancelled`. При `failed` передаётся безопасный `state.error`. Прогресс принимает `{ kind: "indeterminate" }` или `{ kind: "determinate", percent }`, где `percent` — целое от 0 до 100.

Событие `job.changed` из ТЗ передаётся под именем `job:changed` из-за допустимого набора символов Tauri. Событие содержит `schema_version: 1`, возрастающий `sequence` процесса, `timestamp`, `entity_id`, один снимок `job` и `evicted_id` при вытеснении завершённой задачи, иначе `null`. Клиент сначала подписывается, затем запрашивает `list_jobs`, отбрасывает события до номера снимка включительно и при разрыве последовательности снова запрашивает снимок. После перезапуска снимок отражает задачи нового процесса. При размонтировании клиент снимает подписку. Capability выдаёт разрешения подписки и отписки Tauri локальному окну `main`. [Tauri capabilities](https://v2.tauri.app/security/capabilities/).

## Поиск каталога

| Команда | Аргументы | Результат |
|---|---|---|
| `start_catalog_search` | `{ query: { requestId, query, sources, filters? }, channel }` | Подтверждение постановки и частичные результаты по каналу Tauri |
| `cancel_catalog_search` | `{ requestId }` | Идемпотентная отмена текущего запроса по UUID |
| `next_catalog_page` | `{ requestId, source, page }` | `true` при постановке следующей страницы или повтора отказавшей страницы. `false` для устаревшей, уже ожидающей или недоступной страницы |
| `list_catalog_categories` | `{ source }` | До 1024 категорий с `{ id: { source, id }, name }` |

Доступ имеет локальный WebView окна `main`. Запрос содержит UUID v4, текст до 512 байт и уникальные источники `modrinth`, `curseforge`, `local`. Пустой текст разрешён при активном фильтре. `filters` принимает `kind`, `gameVersion`, `loader`, `license`, `environment`, `releaseChannel`, `sort` и `categories: { mode, ids }`. Категории содержат до восьми уникальных ID с пространством источника и режимом `all` или `any`.

Событие содержит `request_id`, `source`, `page` с отсчётом от 1 и `status`. Для `ready` передаются до 12 карточек с ID источника, названием и кратким описанием и состояние `next` (`more`, `end`, `limited`, `unknown`). Пустая страница может иметь продолжение, например после дедупликации. `unavailable` обозначает отключённый или незарегистрированный источник. `error` содержит безопасный `AppError`. React отбрасывает события старых UUID и номера страницы, отличного от ожидаемого. Курсоры провайдеров остаются в Rust.

Карточка источника также передаёт `author`, `kind`, `icon_url`, `kinds`, `game_versions` и `loaders`. Первые три поля допускают `null`. С 08D добавлены необязательные `categories` (до 64 названий по 120 символов) и `downloads` (Modrinth downloads или CurseForge downloadCount). При отсутствии сведений передаётся `null`. Клиент показывает безопасные целые значения отдельно для каждого источника. Списки содержат известные значения источника. Версии и загрузчики описывают выдачу на уровне проекта. Совместимость проверяется для конкретного файла. URL изображения ограничен HTTPS CDN своего источника и не содержит параметров, учётных данных или фрагментов.

При изменении групп событие `ready` дополнительно передаёт `matches` со всеми действующими парами. Каждая пара содержит временный `canonical_id` (UUID v4) и два исходных `projects` в порядке Modrinth, CurseForge. Отсутствие поля сохраняет прежний состав, пустой массив отзывает все пары. Страница и новый состав применяются атомарно. По истечении операции matching канал передаёт `{ request_id, matches: [] }` без номера страницы. Исходные карточки разворачиваются на сохранённых позициях, а событие со старым UUID игнорируется.

Команда поиска принимает исходный текст и нормализует его в Rust. При режиме `relevance` порядок внутри каждой новой страницы уточняется по совпадениям названия, slug и описания. Ранее выданные страницы сохраняют порядок. [Правила релевантности](ARCHITECTURE.md#поиск-каталога)

## Страница проекта

Команды доступны локальному WebView окна `main`. Активный `view` привязан к одному исходному `ProjectId` и хранится в памяти.

| Команда | Payload | Результат |
|---|---|---|
| `start_project_view` | `{ view, project }` | Регистрация просмотра исходного `ProjectId` по UUID v4 |
| `read_project_view` | `{ request: { action: "overview", view } }` | Карточка источника, описание, авторы, метаданные, ссылки, галерея, `suggestions` и снимок `reverse` |
| `read_project_view` | `{ request: { action: "supplement", view } }` | Полное HTML-описание CurseForge с `suggestions` или участники команды Modrinth |
| `read_project_view` | `{ request: { action: "versions", view, offset } }` | Исходные версии, их метаданные и необязательный следующий offset |
| `read_project_view` | `{ request: { action: "files", view, version } }` | Файлы загруженной версии, точные составные ID, размер, хеши и политика распространения |
| `read_project_view` | `{ request: { action: "changelog", view, version } }` | Markdown Modrinth или HTML журнала файла CurseForge. Пустое содержимое возвращается как `null` |
| `read_project_view` | `{ request: { action: "dependencies", view, version } }` | Исходные декларации и `assessments` с отдельными статусами существования и типа. `truncated` показывает срабатывание лимита 128 деклараций |
| `close_project_view` | `{ view }` | Отмена активного просмотра с этим UUID |
| `open_project_link` | `{ url }` | Открытие проверенной HTTPS-ссылки в системном браузере |

Регистрации упорядочены на стороне клиента. Rust отменяет предыдущий просмотр и отклоняет чтение по отозванному UUID. Файлы, changelog и связи доступны для версий, полученных в активном просмотре. Ошибки разделов возвращаются отдельно через `AppError`. При переключении источника клиент сохраняет вкладку, фильтры, исходные ID выбора, галерею и позицию пагинации версий. Страницы версий повторно загружаются в новом просмотре.

`suggestions` относится к тексту проекта и сохраняет формулировку, состояние цели, доказательства и причину оценки. `reverse` содержит наблюдения с исходным проектом, версией или файлом, типом контента при наличии и доступной официальной страницей. Покрытие `partial` означает снимок ограниченного поиска. Пустой частичный список означает отсутствие наблюдений в этой выборке. `unavailable` означает отсутствие снимка.

Галерея использует HTTPS CDN соответствующего источника. Markdown рендерится с отключённым встроенным HTML. HTML CurseForge разбирается в инертном шаблоне и переносится в UI как разрешённые элементы React без исходных атрибутов. Разрешённые ссылки открываются после явного нажатия и проверки URL в Rust.

## Предпросмотр установки

Команды доступны только локальному WebView окна `main` и работают строго в режиме чтения (без записи в SQLite, lockfile и ФС). Все входящие DTO используют `#[serde(deny_unknown_fields)]` и проверяют UUID v4, ограничения размеров, допустимые имена миров для датапаков и криптографические отпечатки подтверждений. Передача клиентского `installed_snapshot` по IPC запрещена (`INVALID_REQUEST`): при указании `profile_id` профиль, окружение, `lockfile.json` и фактические файлы загружаются исключительно доверенным Rust-сервисом.

| Команда | Payload | Результат |
|---|---|---|
| `preview_installation` | `{ request: PreviewRequest, pins?: PinMode[], preflight?: boolean }` (`profile_id?`, корни, политики, выборы связей, удаления, подтверждения) | `InstallPlanDto` (статус, действия, целевые каталоги, зависимости, конфликты, альтернативы, ручные маршруты, `download_estimate`, `freshness`, `orphan_suggestions`, `rejected_confirmations`, `profile_snapshot?`) |
| `apply_installation` | `{ plan_id, profile_id, expected: FreshnessSnapshotDto }` | `InstallTransactionView` или ошибка. Успех требует completed и finalized |
| `cancel_installation` | `{ plan_id, transaction_id }` | Признак принятия запроса отмены на допустимой стадии |
| `cancel_installation_preview` | `{ revision }` | Отмена активного расчёта предпросмотра по UUID v4 |
| `verify_preview_freshness` | `{ request: VerifyFreshnessRequest }` | `{ fresh, current, reasons }` — проверка актуальности `FreshnessSnapshot` (с привязкой `datapack_world` и live-снимка профиля при наличии `profile_id`) |

`PreviewService` запускает расчёт через `JobManager`, отменяет предыдущий незавершённый расчёт при новом запросе и защищает активный слот по `run_id`, а при `profile_id` выполняет повторную проверку согласованности профиля, lockfile и каталогов до и после `Resolver`. Сырые поля `source_metadata` провайдеров, абсолютные пути хоста и секреты исключены из ответа. В 08E только для сохранённого профильного черновика с массивом закреплений в порядке корней доступен одноразовый `plan_id` (UUID, до 300 секунд). Значение отсутствует или равно null при отсутствии исполнимых изменений. Без массива сохраняется предпросмотр E06. Для Vanilla используется `{other: "vanilla"}`. Действия привязаны к клиенту Java Edition. Отдельная команда E06 проверки актуальности не авторизует применение. При применении снимок с содержимым черновика сверяет сам InstallEngine. Прогресс приходит через `install:changed`. Событие завершения само по себе не подтверждает успех запроса.

### Предварительная проверка точных файлов MH-E07-09

Без `preflight` предварительное скачивание отключено. Значение `true` требует `profile_id`, массива `pins` и совпадения запроса с сохранённым черновиком. Для частично разрешённого плана Rust проверяет доступные для прямой загрузки моды. Сетевые адреса, размер, хеши и тип файла поступают от зарегистрированного провайдера. Минимум один из SHA-256 и SHA-512 обязателен. Маршрут ручной загрузки сохраняется. Если требуется восстановление, предварительная проверка возвращает `PROFILE_NEEDS_REPAIR` без автоматического изменения профиля.

Событие `preview:preflight` окна `main` содержит только `{revision, stage}`. Стадии `downloading` (получение через DownloadManager, включая попадание в кеш), `analyzing` (повторная проверка байтов и анализ) и `resolving` (повторный расчёт) относятся к текущей ревизии. Для отмены используется `cancel_installation_preview`. Событие не даёт права на применение. В `compatibility_findings[].reasons[].expected` доступны объявленные требования к mod ID и диапазону версий. Неизвестные данные оставляют план без права применения.

Файлы остаются в общем кеше. Установка начинается отдельно через `apply_installation`. Rust повторно проверяет сохранённый черновик, ревизию профиля, точные цели и их хеши до выдачи одноразового идентификатора. Отпечаток включает полученные доказательства. Изменение целей при повторном разрешении исполняемого плана вызывает `PLAN_STALE`.

## Долговечный черновик и снимок профиля

С 08E для замены обязательно передать UUID текущей записи в `expected.revision` и новый UUID в `draft.draft_revision`. Пропуск expected и null в revision допускают только создание. Сверка и запись выполняются в одной транзакции SQLite. Устаревший запрос получает `PLAN_STALE`. После загрузки черновика клиент пересчитывает план, подтверждения не сохраняются.

Команды доступны только локальному WebView окна `main`, валидируют UUID v4 и используют `#[serde(deny_unknown_fields)]`. Новые файловые разрешения Tauri не добавляются.

| Команда | Payload | Результат |
|---|---|---|
| `get_build_draft` | `{ profile_id?: Uuid }` | `DraftLoadOutcome`: `not_found`, `loaded` (`draft`, `profile_revision_changed`, `current_profile_revision`, `recalculation_required: true`), `unsupported_version` или `corrupted` |
| `save_build_draft` | `{ draft: SaveDraftInput, expected?: {revision: UUID | null} }` | Сохранённый `PersistentDraft` с `schema_version: 1` и доверенной `profile_revision` (подтверждения и запрещённые поля провайдеров отклоняются как `INVALID_REQUEST`) |
| `delete_build_draft` | `{ profile_id?: Uuid }` | `{ deleted: boolean }` |
| `get_profile_snapshot` | `{ profile_id: Uuid }` | Read-only `ProfileInstalledSnapshot` (`lockfile`, `entries`, `counts`, `warnings`, `complete`, `stale`, `truncated`, `state_fingerprint`) с относительными путями без путей хоста и секретов |

Ошибки хранилища черновиков используют код `DRAFT_STORAGE_FAILED`; ошибки занятых профилей, путей, отмены и лимитов используют существующие `PROFILE_LOCKED`, `PROFILE_NOT_FOUND`, `PROFILE_INVALID_STATE`, `PATH_INVALID`, `PROVIDER_CANCELLED`, `LOCAL_READ_FAILED`, `UNSAFE_ARCHIVE` и `LOCAL_LIMIT_EXCEEDED`.

## Профили

### Локальный контент профиля (MH-E07-06)

`get_profile_snapshot` возвращает имя из локального дескриптора в `metadata_title`, если оно доступно. Остальные поля снимка сохраняют версию, тип, источник, активность, закрепления и целостность. Клиент может использовать имя файла как подпись неизвестного контента.

| Команда | Вход | Результат |
| --- | --- | --- |
| `list_profile_worlds` | `profile_id` | Ограниченный список `name` и `status` (`valid`, `unknown`, `unavailable`), признаки неполноты и недоступности `saves/`. |
| `import_local_content` | Двоичное тело JAR/ZIP до 128 МиБ. Заголовок `x-modhub-import` содержит ASCII JSON с `profile_id`, `expected_revision`, `filename`, `datapack_world`. | Транзакция, имя, тип, относительный путь и уровень совместимости. Импорт сохраняет `manual` и локальные хеши. |
| `identify_local_content` | `profile_id`, `entry_key` | По одной оценке Modrinth и CurseForge. `exact_file` содержит `file`, `probable_project` содержит `project`, `unknown` и `unavailable` не содержат ID. Результат консультативный. |
| `preview_content_activity` | `profile_id`, `entry_key`, `enabled` | Ревизия, отпечаток снимка, покрытие, ключи затронутых файлов и причина блокировки. |
| `set_content_activity` | `activity`, `expected_revision`, `snapshot_fingerprint` | Повторная серверная проверка зависимостей и транзакция обратимого перехода `.disabled`. |
| `watch_profile_content` | `profile_id` для запуска или `null` для остановки. Необязательный `watch_id` ограничивает остановку выбранной подпиской. | Текущее состояние подписки. Событие `profile:content_changed` передаёт `profile_id`, `watch_id`, `generation`, `reconciliation_required`, `unavailable`. Пропуск поколения означает необходимость сверки. |

Все команды доступны локальному окну `main`. Изменения проходят под блокировкой профиля и через существующий журнал. Смена содержимого делает старые снимки плана и их подтверждения неактуальными. Для `delete_profile` с `needs_repair` требуется `confirm_recovery_loss: true` наряду с обычным `request.confirm: true` и актуальной ревизией. Это удаляет изолированный каталог вместе с журналом и резервными копиями профиля.

Команды доступны только локальному WebView окна `main`. Все входящие аргументы используют `#[serde(deny_unknown_fields)]`, проверяют UUID v4 и границы полей; в ответе `Profile` передаётся относительный идентификатор каталога `profiles/<uuid>` без сырых путей хоста и без секретов (`account_ref` хранит только ссылку на аккаунт).

| Команда | Payload | Результат |
|---|---|---|
| `list_profiles` | `{ include_archived?: boolean }` | Список профилей (исключая `deleting`), отсортированный по `updated_at DESC, id ASC` |
| `get_profile` | `{ id }` | Полная карточка профиля `Profile` по UUID v4 |
| `create_profile` | `{ profile: CreateProfileInput }` | Созданный профиль в состоянии `draft` с изолированным каталогом `profiles/<uuid>` |
| `update_profile` | `{ profile: UpdateProfileInput }` | Обновлённый профиль с новой `revision` (поддерживает явный `null` для сброса nullable-полей; смена `game_version`/`loader` запрещена) |
| `clone_profile` | `{ request: CloneProfileInput }` | Новый профиль в состоянии `draft` с копированием `saves`/`config`/`screenshots` только по явным флагам |
| `archive_profile` | `{ request: { id, expected_revision } }` | Перевод профиля в `archived` с ротацией `revision` |
| `restore_profile` | `{ request: { id, expected_revision } }` | Восстановление строго из `archived` в `draft` с ротацией `revision` |
| `delete_profile` | `{ request: { id, expected_revision, confirm: true }, confirm_recovery_loss?: boolean }` | Удаление изолированного каталога и записи БД. Для профиля в `needs_repair` требуется подтверждение потери данных восстановления. |

С MH-E07-09 клиент передаёт в `CloneProfileInput` поля `source_id`, `expected_revision` (UUID v4 из открытой формы) и `name`. Флаги `copy_worlds`, `copy_config`, `copy_screenshots` по умолчанию выключены. Прежний запрос без ревизии возвращает `INVALID_REQUEST`. Rust под блокировкой источника отклоняет расхождение с `PROFILE_REVISION_MISMATCH` до создания каталога. Обновить данные и повторно получить решение пользователя. Занятый источник возвращает `PROFILE_LOCKED`, состояние `needs_repair` даже без активного журнала возвращает `PROFILE_NEEDS_REPAIR`. У копии собственная ревизия. Разрешения окна не изменились.

Ошибки профилей используют стабильные коды `PROFILE_NOT_FOUND`, `PROFILE_LOCKED` (`retryable: true`), `PROFILE_REVISION_MISMATCH`, `PROFILE_INVALID_STATE` и `PROFILE_STORAGE_FAILED`.

## Менеджер загрузок

Очередью управляет `downloads_manager::DownloadManager`. Её снимок используется панелью активности и разделом загрузок.

- **Снимок и элементы очереди:** `DownloadQueueSnapshot { sequence, summary: DownloadQueueSummary, items: Vec<DownloadItemView> }`. `DownloadItemView` содержит устойчивый `id: DownloadId`, `parent_job_id`, `kind`, `source`, `pool`, `filename`, исходные `source_project_id`/`source_version_id`/`source_file_id`, `state: DownloadState`, `progress: DownloadProgress { bytes_downloaded, total_bytes, percent, indeterminate }`, `speed_bytes_per_sec`, `eta_seconds`, `integrity_level` (`none | local_fingerprint_only | verified_expected_hash`), `supports_range`, `retry_count`, `artifact_sha256`, `available_actions: Vec<DownloadAction>` (`pause | resume | cancel | retry | remove_from_history | open_official_page`), `failure: Option<DownloadFailureView { code, reason, message_key, retryable }>`, `created_at` и `updated_at`.
- **Событие прогресса и переходов:** `"download:changed"` (`DownloadChangedEvent { schema_version, sequence, timestamp, entity_id, item, summary }`) с ограничением частоты отправки (`>= 200 мс` для потокового прогресса и немедленной доставкой смен состояний/ошибок).
- **Коды ошибок загрузок (`error.rs` / `src/shared/ipc/app-error.ts`):** `FILE_RESTRICTED` (`errors.file_restricted`), `HASH_MISMATCH` (`errors.hash_mismatch`), `DISK_FULL` (`errors.disk_full`), `DOWNLOAD_NOT_FOUND` (`errors.download_not_found`), `DOWNLOAD_CAPACITY` (`errors.download_capacity`, `retryable: true`), `DOWNLOAD_INVALID_STATE` (`errors.download_invalid_state`) и `DOWNLOAD_STORAGE_FAILED` (`errors.download_storage_failed`).
- **Ограничения URL и источников:** ручные/запрещённые маршруты (`DownloadAccess::Manual`, `Blocked`, `Unknown`) отклоняются с `FILE_RESTRICTED` до сетевого вызова, секретные заголовки провайдеров не пересылаются на сторонние CDN или при перенаправлениях, а временные URL с query/fragment (`?`, `#`) не сохраняются в SQLite.

## Глобальная активность и загрузки

| Команда Tauri | Аргументы | Результат |
|---|---|---|
| `get_activity_snapshot` | `{}` | Текущая очередь, транзакции с фазой и профилем, связи транзакций с физическими загрузками, состояния восстановления и список JobManager |
| `control_activity_download` | `{ id: DownloadId, action: pause \| resume \| cancel \| retry }` | Подтверждение действия или `AppError` |
| `cancel_activity_install` | `{ id: InstallTransactionId }` | Запрос отмены одной транзакции до границы фиксации |

Все три команды доступны локальному окну `main`. События `job:changed`, `download:changed`, `install:changed` и `install:recovery_changed` инициируют повторное чтение. Номера событий сравниваются отдельно по каждому потоку. Backend отдаёт текущие записи и до 64 недавних терминальных загрузок и транзакций каждого вида. Снимок очищает поля восстановления с путями и не сериализует SHA-256 артефакта. Физическая загрузка с несколькими ожидающими потребителями допускает паузу и возобновление, отмена потребителя выполняется через его установку. Повтор физической загрузки проверяет состояние, дедупликацию и лимит очереди. Он не запускает закончившуюся установку заново.

## Транзакционный движок установки

Внутренняя модель транзакционного выполнения (`modhub::install`, `install_engine::InstallEngine`) подготавливает типизированные контракты для будущего Adaptive Spatial UI (глобальной панели активности, карточки профиля и контекстного бокового интерфейса); публичные команды Tauri IPC для запуска установки и пользовательский UI отнесены к срезу `MH-E07-08`, а автоматический запуск recovery при старте — к `MH-E07-05`.

- **Снимок транзакции и прогресс:** `InstallTransactionView { transaction_id, profile_id, job_id, source_revision, target_revision, state: InstallTransactionState, phase: InstallPhase, commit_stage: CommitStage, progress: InstallProgress, counts: InstallOpCounts, integrity_summary: IntegritySummary, failure: Option<InstallFailureDetail>, cancellable, updated_at }`. Поле `progress` (`InstallProgress { phase, completed_steps, total_steps, bytes_processed, total_bytes, percent, indeterminate, current_item }`) сохраняет `total_bytes: None`, `percent: None` и `indeterminate: true`, когда общий объём неизвестен.
- **Событие прогресса и переходов:** `"install:changed"` (`InstallChangedEvent { schema_version: 1, sequence, timestamp, entity_id, transaction }`) различает фазы `preparing`, `downloading`, `verifying`, `backing_up`, `installing`, `committing`, `rolling_back`, `completed`, `cancelled`, `failed` и `needs_repair`.
- **Причины блокировки и ошибки (`InstallBlockedReason`, `error.rs`, `src/shared/ipc/app-error.ts`):** структурированные причины (`profile_locked`, `profile_running`, `profile_invalid_state`, `profile_needs_repair`, `profile_revision_mismatch`, `plan_stale`, `missing_confirmations`, `plan_blocked`, `manual_download_required`, `unavailable_artifact`, `unresolved_conflict`, `distribution_restricted`, `filename_collision`, `protected_file_conflict`, `insufficient_disk_space`, `unsafe_archive`, `hash_mismatch`, `corrupted_lockfile`, `unsupported_content_type`, `datapack_world_required`) и коды ошибок `PLAN_STALE` (`error.plan_stale`), `INSTALL_CONFLICT` (`error.install_conflict`), `INSTALL_STORAGE_FAILED` (`error.install_storage_failed`) и `PROFILE_NEEDS_REPAIR` (`error.profile_needs_repair`) с EN/RU переводами.
- **Граница доверия:** движок не принимает пути, хеши и утверждения о совместимости или установленном состоянии от frontend — все проверки (`ProfileInstalledSnapshot`, `FreshnessSnapshot`, `InstallPlan::verify_executable`, `DownloadManager`, проверка хешей/архивов и целевые каталоги) выполняются исключительно в Rust.
- **Аварийное восстановление и ремонт (`MH-E07-05`):** при старте приложения и при открытии профиля (`get_profile`, `get_profile_snapshot`, `preview_installation` с `profile_id` без preflight) автоматически выполняется сверка незавершённых транзакций (`install_engine::recovery`). Событие `"install:recovery_changed"` (`RecoveryChangedEvent { schema_version: 1, sequence, timestamp, entity_id, profile: ProfileRecoveryView, summary: RecoveryActivitySummary }`) и проекции в `src/shared/ipc/install.ts` (`toProfileCardRecoveryState`, `toGlobalActivityRecoveryItems`) покрывают все состояния Adaptive Spatial UI (`checking_incomplete`, `recovering`, `rolling_back`, `finalizing_commit`, `recovered`, `needs_repair`) и `ProfileLockReason` (`checking_recovery`, `recovering`, `rolling_back`, `finalizing_commit`, `installing`, `running`, `deleting`, `needs_repair`, `busy`) с RU/EN ключами `install.recovery.*` и `install.lock.*` без вычисления фиктивного процента при `total_bytes = null`. Новых разрешений Tauri и команд IPC не добавлялось; при незавершённой или `needs_repair` транзакции `update_profile`/`archive_profile`/`clone_profile` отклоняются с `PROFILE_LOCKED`/`PROFILE_NEEDS_REPAIR` во избежание рассинхронизации `revision`.

## Обновление и миграция профиля (MH-E07-07)

Команды обновлений и миграции (`updates_ipc.rs`, `src/shared/ipc/updates.ts`) доступны только локальному WebView окна `main` (`capabilities/main.json`). Входящие запросы и вложенные типы (`UpdateScope`, `IgnoredVersionEntry`, `MigrationDecision`, `MigrationEntryDecision`, `ApplyPlannedActionRequest`) используют `#[serde(deny_unknown_fields)]`, проверяют UUID v4, допустимые версии игры/загрузчика и ограничения объёма (`MAX_UPDATE_ENTRIES = 2048`, `MAX_IGNORED_VERSIONS = 256`, `MAX_MIGRATION_DECISIONS = 2048`, `MAX_CONFIRMATIONS = 64`). Выполнение разрешено только для закэшированных планов с `can_apply == true`, совпадением вида операции (`migration` vs update) и подтверждённым `FreshnessSnapshot`.

| Команда | Payload | Результат |
| --- | --- | --- |
| `check_profile_updates` | `{ request: { profile_id, entry_keys?, policy, ignored_versions, java_version?, side? } }` | `ProfileUpdateCheckReport`: статусы (`update_available`, `up_to_date`, `pinned`, `manual_file`, `locally_modified`, `untracked`, `incompatible`, `manual_route`, `indeterminate`, `metadata_unavailable`, `unknown_origin`, `disabled`), причины блокировки, диффы версий и проверенные `official_url` |
| `plan_profile_updates` | `{ request: { revision, profile_id, scope: single \| selected \| all_eligible, policy, ignored_versions, target_overrides, java_version?, side?, datapack_world?, relationship_choices, confirmations } }` | `UpdatePlanPreviewDto`: единый `InstallPlanDto` (`Resolver`), сводка изменений/конфликтов/новых зависимостей, `blocked_reasons`, `can_apply` |
| `apply_profile_updates` | `{ request: { profile_id, plan_revision, expected_freshness } }` | Транзакция `InstallTransactionView` через `InstallEngine::execute_plan` с повторной проверкой `FreshnessSnapshot` и `ConfirmationToken` |
| `preview_profile_migration` | `{ request: { revision, profile_id, target_game_version, target_loader, target_loader_version?, java_version?, side?, datapack_world?, policy, decisions, relationship_choices, confirmations } }` | `ProfileMigrationPreviewDto`: сравнение окружений, `world_safety` (`saves_preserved`, `config_preserved`, `auto_conversion_performed: false`, `world_compatibility_guaranteed: false`), оценки по файлам, сводка, `InstallPlanDto`, `can_apply` |
| `apply_profile_migration` | `{ request: { profile_id, plan_revision, expected_freshness } }` | Транзакция `InstallTransactionView` через `InstallEngine::execute_plan` с verified pre-migration backup (`saves/`, `config/`, `lockfile.json`), обратимым отключением `.disabled` и атомарной фиксацией целевого окружения |
| `cancel_profile_plan` | `{ revision }` | Кооперативная отмена активного планирования или исполнения с переданной UUID v4 ревизией (пустой ответ, результат определяется по состоянию операции) |
| `list_profile_backups` | `{ profile_id }` | Список верифицированных резервных копий профиля (`ProfileBackupSummary` без сырых путей хоста и флагом `world_compatibility_guaranteed: false`) |

Интерфейс использует модели `UpdateListState` и `MigrationPreviewState` из `src/app/profile-updates.ts`. Команды и ошибки локализованы в RU/EN. Коды технической диагностики Resolver доступны в подробностях.

### Применение в MH-E07-08G

В ответ list_profile_backups добавлено поле `transaction_id: string | null` из существующей связи SQLite. Отсутствие связи не подтверждает создание копии для текущего запуска. Проверка хешей относится ко времени создания. IPC не выдаёт путь к архиву.

При подтверждении действия UI повторяет планирование с исходной UUID ревизии и добавляет только выданный для этого действия токен. Изменение набора файлов, политики или окружения сбрасывает подтверждения. Apply получает только `profile_id`, `plan_revision` и `expected_freshness`. Ключи отключаемых файлов участвуют в отпечатке снимка. Повторно использовать подтверждение отключения для удаления нельзя.

При неполном графе, отклонённых подтверждениях, конфликте, ручном маршруте или устаревшем снимке выполнение блокируется. Статус `partially_resolved` возможен при неизвестных метаданных даже для полного графа. UI показывает замечания, требует явное согласие и учитывает `can_apply`. Окончательная проверка принадлежит Rust `verify_executable`. Успех требует совпадения профиля, исходной ревизии и итога `completed / finalized`.

События `install:changed`, `install:recovery_changed`, `download:changed` и `job:changed` обслуживает существующий Activity Center. Внутреннее событие UI `modhub:installation-settled` инициирует повторное чтение профиля и цели каталога. После успешного применения повторная проверка ограничена затронутым профилем.
