# Design

## Context

В действующем встроенном installer `Plan` управляет сценарием из `src/installer/plan.rs`. В Python-прототипе уже есть отдельный `Runner`, который исполняет декларативные планы из `installer_prototype/main/plans.py`. Для переноса структуры и правил исполнения используем в порядке приоритета [код прототипа](../../../installer_prototype/), [python_prototype.md](../embedded-installer-2/python_prototype.md), [runner_framework.md](../embedded-installer-2/runner_framework.md) и остальные артефакты `embedded-installer-2`.

## Goals / Non-Goals

Дизайн описывает внутренний API `Runner framework` для Rust, сценарии Ergo Switcher и их подключение к основному бинарнику. Python-подобные сниппеты показывают сущности, их связи и порядок вызовов. Многоточие опускает вспомогательные операции.

## Decisions

- Встроенный Rust installer работает с открытым дескриптором запущенного ELF по [правилам интеграции](integration.md#подготовка-запуска). Это решение имеет приоритет над моделью источника по пути из Python-прототипа.
- При переносе `Runner framework` и планов код прототипа определяет их поведение. Для внешнего контракта встроенных команд действует прежняя спецификация с изменениями из [сверки пользовательского контракта](integration.md#сверка-пользовательского-контракта).
- [Runner framework](runner_framework.md) · дизайн первого этапа.
- [Сценарии Ergo Switcher](installer_scenarios.md) · дизайн второго этапа.
- [Интеграция с основным бинарником](integration.md) · дизайн третьего этапа.
