# Известные ограничения

- **LocalProvider.** Поддержаны дескрипторы Fabric и Quilt schema 1, Forge и NeoForge TOML, корневой `pack.mcmeta` с каталогами `assets` или `data` и шейдеры с корневым `shaders`. Legacy и вложенные архивы не открываются. Составные декларации доступны как метаданные. Идентификатор снимка меняется при изменении байтов файла.

- **CurseForge live smoke — DEFERRED.** В текущей сессии отсутствует `CURSEFORGE_API_KEY`. Для проверки нужен официальный ключ, разрешённый для ModHub. [Локальная настройка](DEVELOPMENT.md#локальная-проверка-curseforge).
- **CurseForge API.** Назначение классов определяется ответом Categories. Поиск поддерживает одну категорию, а фильтр загрузчика требует версию Minecraft. API возвращает хеши файлов и предоставляет отдельный поиск по отпечаткам. Обратные зависимости и поиск по SHA-1/MD5 через общий контракт имеют статус `Unsupported`. Доступность файла и разрешение распространения проверяются независимо.
- **Публикация CurseForge — DEFERRED.** Схема публичной авторизации и условия распространения требуют отдельного решения. Опубликованные условия API ограничивают хранение и кеширование полученных данных. Реальные ответы используются в памяти для текущей операции. [Условия API](https://support.curseforge.com/support/solutions/articles/9000207405-curse-forge-3rd-party-api-terms-and-conditions) · [Настройка распространения](https://support.curseforge.com/en/support/solutions/articles/9000207877).
- **RustSec.** Сохраняется информационное предупреждение о `chrono 0.4.45`. [RUSTSEC-2026-0543](https://rustsec.org/advisories/RUSTSEC-2026-0543.html).
- **Инфраструктура — DEFERRED.** Playwright E2E, политика `cargo-deny` и hosted CI. [План CI](CI.md).
