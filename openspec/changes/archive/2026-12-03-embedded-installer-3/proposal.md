# Proposal

## Why

Рабочий Python-прототип installer определил DSL, сущности, их связи и правила исполнения для установщика Ergo Switcher. Откладываем `embedded-installer-2` и используем его результаты, чтобы перенести эту структуру в основной Rust-код в рамках `embedded-installer-3`.

## What Changes

- Реализовать installer как часть основного бинарника Ergo Switcher на основе рабочего прототипа.
- Сохранить границу между общим `Runner framework` и сценариями `install` и `uninstall` для Ergo Switcher. Сценарии описывают шаги через DSL и используют общий API для их исполнения.
- Зафиксировать структуру API и примеры планов в дизайне с помощью Python-подобного псевдокода. Вспомогательные детали в сниппетах можно опустить.
- Сохранить в репозитории Python-прототип и действующий installer.

При расхождениях приоритет определяется порядком источников.

1. [Код Python-прототипа](../../../installer_prototype/).
2. [Описание Python-прототипа](../embedded-installer-2/python_prototype.md).
3. [Описание Runner framework](../embedded-installer-2/runner_framework.md).
4. [Design](../embedded-installer-2/design.md), [proposal](../embedded-installer-2/proposal.md) и остальные артефакты `embedded-installer-2`.

## Capabilities

### New Capabilities

### Modified Capabilities

- `installation` — пользовательское поведение встроенных команд `install` и `uninstall` при переходе на реализацию на основе прототипа. Расхождения описаны в [дизайне интеграции](integration.md#сверка-пользовательского-контракта).

## Impact

Встроенные подкоманды `install` и `uninstall`, внутренний API installer и сценарии установки и удаления Ergo Switcher. [Дизайн](design.md)
