# Spec Delta

## MODIFIED Requirements

### Requirement: Настройки через трей

True Switcher SHALL предоставлять в трее независимые настройки `auto_switch`, `pattern_switch`, `manual_switch_sound`, `auto_switch_sound` и `auto_switch_toggle_sound`. Доступные переключатели SHALL отображать текущие значения и применять изменения сразу.

#### Scenario: Изменение настройки

- **WHEN** пользователь меняет доступный переключатель
- **THEN** новое значение вступает в силу без перезапуска, отображается в меню и сразу сохраняется в `config.toml`

#### Scenario: Включение автосвитча при трёх и более раскладках

- **WHEN** автосвич выключен, словари загружены и в KDE настроено более двух раскладок
- **THEN** включение автосвича в трее недоступно, а подпись пункта указывает причину в скобках

#### Scenario: Выключение автосвитча при трёх и более раскладках

- **WHEN** автосвич включён и в KDE настроено более двух раскладок
- **THEN** пользователь может выключить автосвич через трей

#### Scenario: Добавление раскладки при включённом автосвитче

- **WHEN** пользователь добавляет третью раскладку KDE при включённом автосвиче
- **THEN** автосвич остаётся включённым

#### Scenario: Reload после изменения в памяти

- **WHEN** пользователь меняет настройку через трей, запись успешна и пользователь выбирает `Reload`
- **THEN** True Switcher загружает сохранённое значение из `config.toml`

#### Scenario: Подменю звуков

- **WHEN** пользователь открывает обычное меню трея
- **THEN** перед `Log level` отображается подменю `Sounds`
- **AND** переключатели `Manual switch sound`, `Auto-switch sound` и `Auto-switch toggle sound` находятся только в этом подменю и идут в указанном порядке
- **AND** переключатели режимов `Auto-switch` и `Pattern switch` доступны по своим обычным пунктам

#### Scenario: Изменение звука тогла

- **WHEN** пользователь меняет `Auto-switch toggle sound` в подменю `Sounds`
- **THEN** меняется и сохраняется только `[general].auto_switch_toggle_sound`
- **AND** изменение этого флага не воспроизводит сигнал тогла

### Requirement: Секции пользовательского конфига

True Switcher SHALL читать пользовательские параметры из секций `[general]`, `[hotkeys]` и `[heuristics]`, а `[[dict]]` и `[[switch_rules]]` из корня `config.toml`.

#### Scenario: Расположение параметров

- **WHEN** True Switcher загружает `config.toml`
- **THEN** он читает `auto_switch`, `pattern_switch`, `manual_switch_sound`, `auto_switch_sound`, `auto_switch_toggle_sound`, `log_level` и `mouse_motion_pause_ms` из `[general]`
- **AND** он читает `switch_key`, `teach_modifiers` и `auto_switch_hotkey` из `[hotkeys]`
- **AND** он читает `ambiguity_score_floor`, `dict_skip_pattern`, `punctuation`, `punctuation_split_scoring` и `split_score_penalty` из `[heuristics]`

#### Scenario: Минимальный конфиг

- **WHEN** конфиг содержит только корректный `hotkeys.switch_key`
- **THEN** True Switcher загружает конфиг и применяет значения по умолчанию для отсутствующих параметров

## ADDED Requirements

### Requirement: Хоткей рядом с Auto-switch

В обычном меню трея True Switcher SHALL показывать действующий `auto_switch_hotkey` справа от пункта `Auto-switch` в том же формате, что в `Edit hotkeys`.

#### Scenario: Отображение в разных состояниях

- **WHEN** пользователь открывает меню трея, а действующий хоткей — `Alt+Pause`
- **THEN** `Alt+Pause` отображается справа от `Auto-switch` независимо от того, показан пункт как доступная или неактивная галка либо как подменю

#### Scenario: Переназначение и Reload

- **WHEN** пользователь переназначает хоткей через `Edit hotkeys` или применяет конфиг через `Reload`
- **THEN** пункт `Auto-switch` показывает новое действующее сочетание с момента его применения
- **AND** если автосохранение переназначения завершилось ошибкой, пункт показывает сочетание, действующее в текущем сеансе

### Requirement: Инициализация конфига звучания

При запуске и `Reload` True Switcher SHALL создавать отсутствующий `sounds.toml` рядом с `config.toml` из встроенного шаблона. Существующий `sounds.toml` SHALL сохранять своё содержимое.

#### Scenario: Конфиг звучания отсутствует

- **WHEN** при запуске или `Reload` отсутствует `sounds.toml`
- **THEN** приложение создаёт его и загружает встроенные сигналы

#### Scenario: Конфиг звучания уже существует

- **WHEN** при запуске или `Reload` существует `sounds.toml`
- **THEN** приложение читает его и сохраняет содержимое файла

#### Scenario: Ошибка инициализации

- **WHEN** создание или чтение `sounds.toml` завершается ошибкой
- **THEN** приложение сообщает путь к файлу и причину, использует встроенные сигналы и продолжает запуск
