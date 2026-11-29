# Spec Delta

## MODIFIED Requirements

### Requirement: Уровень логирования

True Switcher SHALL читать `general.log_level` из конфигурации с уровнем `info` по умолчанию.

#### Scenario: Уровень логирования

- **WHEN** пользователь задаёт неподдержанное значение уровня
- **THEN** значение отклоняется как ошибка конфигурации
