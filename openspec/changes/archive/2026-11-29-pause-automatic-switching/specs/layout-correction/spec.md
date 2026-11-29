## ADDED Requirements

### Requirement: Звук переключения ручной паузы хоткеем

True Switcher SHALL принимать boolean `[general].auto_switch_toggle_sound` в `config.toml` со значением по умолчанию `true` и учитывать его независимо от настроек звуков свича.

#### Scenario: Включение ручной паузы хоткеем

- **WHEN** пользователь включает ручную паузу через `hotkeys.auto_switch_hotkey`, а `general.auto_switch_toggle_sound` равен `true` или отсутствует
- **THEN** воспроизводится один сигнал `auto_switch_disabled`

#### Scenario: Снятие ручной паузы хоткеем

- **WHEN** пользователь снимает ручную паузу через `hotkeys.auto_switch_hotkey`, а `general.auto_switch_toggle_sound` равен `true` или отсутствует
- **THEN** воспроизводится один сигнал `auto_switch_enabled`

#### Scenario: Сигнал отключён

- **WHEN** `general.auto_switch_toggle_sound` равен `false` и пользователь включает или снимает ручную паузу хоткеем
- **THEN** ручная пауза переключается без сигнала

#### Scenario: Переключение через трей

- **WHEN** пользователь меняет состояние через `Pause/unpause`, `Auto-switch` или `Pattern switch` в трее
- **THEN** сигналы `auto_switch_enabled` и `auto_switch_disabled` не воспроизводятся

#### Scenario: Запуск и Reload

- **WHEN** приложение загружает начальное состояние при запуске или после `Reload`
- **THEN** сигналы `auto_switch_enabled` и `auto_switch_disabled` не воспроизводятся

#### Scenario: Неверный тип

- **WHEN** `auto_switch_toggle_sound` задан значением другого типа
- **THEN** загрузка `config.toml` завершается ошибкой с указанием параметра

## REMOVED Requirements

### Requirement: Звук тогла словарного автосвича

**Reason**: Хоткей управляет ручной паузой. Галка `Auto-switch` в трее переключается без сигнала.

**Migration**: `general.auto_switch_toggle_sound` и существующие сигналы применяются к переключению ручной паузы хоткеем.
