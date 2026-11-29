## MODIFIED Requirements

### Requirement: Интеграция с сеансом

Ergo Switcher SHALL устанавливать бинарник `/usr/local/bin/ergo-switcher` со встроенными иконками, правило Polkit `49-ergo-switcher.rules`, системный unit `ergo-switcher.service` и пользовательский unit `ergo-switcher-session.service`. Установщик SHALL включать и запускать пользовательскую службу.

#### Scenario: Интеграция с сеансом

- **WHEN** установка прошла успешно
- **THEN** `ergo-switcher.service` работает от устанавливающего пользователя с дополнительной группой input, а `ergo-switcher-session.service` связывает её с графическим сеансом
- **AND** правило `49-ergo-switcher.rules` разрешает этому пользователю управлять `ergo-switcher.service`
- **AND** системный unit запускает бинарник с флагом `--xdg-from-user-systemd`

#### Scenario: Запуск после установки

- **WHEN** установленная служба запускается для пользователя без кэша иконок
- **THEN** приложение извлекает SVG из бинарника в пользовательский кэш

#### Scenario: Установка из дерева исходников с SVG

- **WHEN** установщик устанавливает службу из дерева исходников, где есть SVG иконок
- **THEN** установщик копирует готовый бинарник и пропускает копирование SVG в `/usr/local/share/ergo-switcher/icons`

### Requirement: Сохранение пользовательских данных

Ergo Switcher SHALL создавать конфиг только при его отсутствии и сохранять пользовательские данные и кэш иконок при удалении.

#### Scenario: Сохранение пользовательских данных

- **WHEN** пользователь запускает make uninstall
- **THEN** установщик удаляет компоненты службы и оставляет конфигурацию, статистику и пользовательский кэш иконок

#### Scenario: Удаление системных SVG предыдущих версий

- **WHEN** пользователь запускает `make uninstall` и в `/usr/local/share/ergo-switcher/icons` остались `icon.svg` или `icon_error.svg`
- **THEN** установщик удаляет эти системные файлы

### Requirement: Метка SELinux

Ergo Switcher SHALL при доступной политике применять и проверять метку бинарника, если не задан ERGO_SWITCHER_INSTALL_SELINUX_SKIP=1.

#### Scenario: Метка SELinux

- **WHEN** проверка метки при обычной установке завершилась ошибкой
- **THEN** установка прерывается с откатом
