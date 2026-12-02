---
name: react-engineer
description: "React, TypeScript, TanStack Query, Zustand и компонентные контракты. Используй, если меняется поведение страницы, состояние или рендеринг."
---

# react-engineer

**Назначение.** React, TypeScript, TanStack Query, Zustand и компонентные контракты.
**Применение.** Меняется поведение страницы, состояние или рендеринг. Пропусти, если только FFI, миграция или визуальное ревью.
**Контекст.** Маршрут, feature, DTO IPC, query keys, локализация.

## Процесс и ограничения

Раздели кеш запросов и UI-state. Проверь cancellation и stale responses. Реализуй loading, empty, error и partial states.

TypeScript strict. Удалённое состояние принадлежит Query, представление — UI. Не дублируй бизнес-логику Rust.

## Проверка и готовность

При наличии манифеста запусти целевые typecheck и компонентные тесты, в том числе клавиатуру.

**Типичные ошибки.** Дублировать query cache в Zustand или перезаписывать выдачу устаревшим ответом.

**ТЗ.** [Опорный раздел](../../../MODHUB_SPEC.md?plain=1#L542) и [индекс требований](../../../docs/SPEC_INDEX.md).
