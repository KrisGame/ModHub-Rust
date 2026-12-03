# Непрерывная интеграция

## PRE-04

`.github/workflows/infrastructure.yml` запускает `ci-check` на GitHub-hosted Windows 2025 для PR, push в main и ручного запуска. Использует полную историю и отключает сохранение checkout credentials. У jobs read-only contents, timeout и отмена устаревших запусков. Проверки PR не получают секреты. Внешние Actions привязаны к полным SHA релизов. Для инфраструктуры кеши и upload артефактов выключены. Node 24, Python 3.12 x64, pnpm 11.25.0, Windows x64-инструменты и wheel подготавливает сам runner. Локальный actionlint и `ci-check` подтверждают конфигурацию и команды. Запуск на GitHub станет возможен после появления remote. [GitHub Actions syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax), [secure use](https://docs.github.com/en/actions/reference/security/secure-use).

## Условия активации

Rust и Frontend CI активированы в E00. Rust job использует toolchain из репозитория, запускает fmt, check, Clippy, unit tests и RustSec через закреплённый `cargo-audit`. Frontend job ставит Node 26.13.1 и pnpm 11.25.0, использует frozen lockfile, выполняет typecheck, lint, format, Vitest и npm Audit, затем собирает Windows executable Tauri без установщика. Infrastructure CI проверяет инфраструктуру без установки продуктовых пакетов. [Политика аудита](SECURITY_ENGINEERING.md#секреты-и-зависимости).

В MH-E00-03 конфигурации проверены локально. На дату приёмки GitHub API вернул 0 запусков Actions для `8c42cf9` на обоих известных адресах. Текущий `origin` — `KrisGame/ModHub-Rust`, `main` на `550cc8c`. Указанный владельцем `KrisGame/ModHub` содержит `main` на `1ed0b73`. Перед первой публикацией на выбранный remote требуется отдельное решение владельца с учётом уже существующей ветки. [ModHub](https://github.com/KrisGame/ModHub) · [ModHub-Rust](https://github.com/KrisGame/ModHub-Rust).

Черновики job в [workflows](ci-templates/) хранятся вне каталога исполняемых workflows. Перед переносом добавь установку инструментов и платформенные prerequisites, подтверди имена команд из манифестов и запусти локальные и hosted проверки с фактическими входами.

| Workflow | Входы и момент | Триггер и политика |
|---|---|---|
| E2E | E01 сценарии Playwright, test bridge, скриншоты и axe. Нативный job после локального пилота и OS/WebView prerequisites | Затронутые UI/IPC PR и main, расширенный набор по dispatch. Хранить очищенные отчёты и screenshot diff 7 дней |
| Cross-platform | E00+ подтверждённые dependencies, сборки и smoke на целевых Windows/Linux/macOS | Windows на PR. Linux/macOS отдельным ручным запуском и перед релизом, по изменениям платформенного кода при необходимости |
| Release | E13+ bundle, тест обновления и миграций, issuer, приватные signing credentials, владельцем согласованы выпуск и лицензия | Только ручной запуск или утверждённый tag. Protect production environment и отделить PR/тестовую подпись. Автопубликация выключена |

Кеши зависимостей будущих job ограничивай хешем lockfile, типом ОС/архитектуры и toolchain. Не кешируй токены, пользовательские данные и каталоги подписи. Используй `--locked` и `--frozen-lockfile`. Кеши из сторонних PR не должны использоваться привилегированным выпуском. Матрицу и limits CI выбирай по фактической нагрузке.

## Выпуск

На E13 выбрать NSIS/MSI через ADR. Подтвердить prerequisites и установленный запуск на чистой ОС. Собрать установщики, проверить подпись платформы и подпись updater, вычислить SHA-256 подписанных файлов, оформить notes, provenance и матрицу поддержки. Выполнить пробное обновление с предыдущей поддерживаемой версии, проверить миграции, сохранность данных, rollback и uninstall. Production secrets выдаются только утверждённому job с минимальными разрешениями. При отсутствующей подписи, релизных разрешениях или обязательных доказательствах job блокируется. [§25 ТЗ](../MODHUB_SPEC.md?plain=1#L660).

## После создания remote

В Dependabot включён только `github-actions` по существующей структуре. Добавь cargo и npm (pnpm) только при появлении поддерживаемых манифестов и lockfiles. Обновления зависимостей проходят review и CI, без автоматического merge. [Dependabot options](https://docs.github.com/en/code-security/reference/supply-chain-security/dependabot-options-reference).

Настрой ruleset main с обязательным Infrastructure CI, PR review и запретом force push. После подключения продуктовых jobs потребуй соответствующие статусы. Настрой secret scanning и push protection, если они доступны. Включи проверку зависимостей для поддерживаемых lockfiles. Проверь поведение на обычном и стороннем PR, обнови список обязательных проверок по фактическим именам. Приватный канал раскрытия указывает владелец. [Rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets).

## Перед публичным размещением

1. Владелец утверждает лицензию ModHub, условия распространения и приватный канал из [SECURITY.md](../SECURITY.md).
2. Проверь список публичных файлов, README, шаблоны, зависимости, историю и раскрываемые Git имена и адреса авторов. Повтори `just secrets-check`. Использование noreply для новых коммитов само по себе не меняет уже записанные адреса.
3. После отдельного разрешения создай remote и проверь первый hosted-запуск Infrastructure CI и доступность Dependabot. Применяй обязательные статусы к фактическим именам jobs и закрой остальные пункты защиты main.
