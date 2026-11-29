# Spec Delta

## MODIFIED Requirements

### Requirement: Секции пользовательского конфига

True Switcher SHALL читать пользовательские параметры из секций `[general]`, `[hotkeys]` и `[heuristics]`, а `[[dict]]` и `[[switch_rules]]` из корня `config.toml`.

#### Scenario: Расположение параметров

- **WHEN** True Switcher загружает `config.toml`
- **THEN** он читает `auto_switch`, `pattern_switch`, `manual_switch_sound`, `auto_switch_sound`, `log_level` и `mouse_motion_pause_ms` из `[general]`
- **AND** он читает `switch_key`, `teach_modifiers` и `auto_switch_hotkey` из `[hotkeys]`
- **AND** он читает `ambiguity_score_floor`, `dict_skip_pattern`, `punctuation`, `punctuation_split_scoring` и `split_score_penalty` из `[heuristics]`

#### Scenario: Минимальный конфиг

- **WHEN** конфиг содержит только корректный `hotkeys.switch_key`
- **THEN** True Switcher загружает конфиг и применяет значения по умолчанию для отсутствующих параметров
