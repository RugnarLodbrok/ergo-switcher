# Spec Delta

## MODIFIED Requirements

### Requirement: Стартовый конфиг

Установщик SHALL создавать `config.toml` копированием `installer/config.example.toml`. Шаблон SHALL содержать явные значения по умолчанию для клавиши коррекции, логирования, режимов переключения, звуков и словарных фильтров, пояснения к настройкам, закомментированный пример `[[switch_rules]]` и два закомментированных примера `[[dict]]` для `us` и `ru` с относительными путями. Настройки SHALL быть сгруппированы в `[general]`, `[hotkeys]` и `[heuristics]` в таком порядке. Секция `[heuristics]` SHALL содержать `threshold = 15.0` и `punctuation_split_scoring = false`. Примеры `[[switch_rules]]` и `[[dict]]` SHALL оставаться корневыми.

#### Scenario: Чистая установка

- **WHEN** пользователь устанавливает True Switcher без существующего `config.toml` и без файлов словарей
- **THEN** новый конфиг содержит `hotkeys.switch_key = "KEY_PAUSE"` и `general.auto_switch = false`, запускается ручная коррекция
- **AND** шаблон задаёт `heuristics.threshold = 15.0`, а примеры `[[dict]]` содержат `target` и `file`
- **AND** шаблон задаёт `heuristics.punctuation_split_scoring = false`
- **AND** комментарии объясняют, куда положить словари и как включить словарный автосвич через `general.auto_switch`
- **AND** комментарий к `[heuristics]` поясняет, что для обычной настройки достаточно значений по умолчанию

#### Scenario: Существующий конфиг

- **WHEN** к началу установки у пользователя есть `config.toml`
- **THEN** установщик сохраняет содержимое файла
