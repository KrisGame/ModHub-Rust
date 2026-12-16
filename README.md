# ModHub

ModHub проектируется как настольное приложение для поиска Minecraft-контента в Modrinth и CurseForge, подготовки совместимых сборок, управления изолированными профилями и запуска лицензионной Java Edition. Планируемые отличия — доказательное сопоставление проектов, понятный план установки и восстановление после сбоев.

Первая целевая платформа — Windows 10/11 x64. На этапе Foundation окно ModHub показывает имя, версию и платформу, полученные по локальному IPC из Rust. Текущая готовность компонентов указана в [состоянии проекта](docs/PROJECT_STATE.md).

```powershell
just doctor
just bootstrap
just dev
just build
just check
```

- [Техническое задание](MODHUB_SPEC.md) и [навигация по требованиям](docs/SPEC_INDEX.md).
- [Задачи](docs/TASKS.md) и [дорожная карта](docs/ROADMAP.md).
- [Руководство разработчика](docs/DEVELOPMENT.md), [правила работы](CONTRIBUTING.md) и [безопасность](SECURITY.md).
- [Работа с ModHub в Codex и Antigravity](docs/AGENT_INFRASTRUCTURE.md).
- [Контракт начальной команды IPC](docs/API_CONTRACTS.md).
