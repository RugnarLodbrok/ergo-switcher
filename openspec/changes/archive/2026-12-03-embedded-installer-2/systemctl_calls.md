### Сценарии использования systemctl в текущем инсталлере

props='--property=LoadState,ActiveState,UnitFileState,FragmentPath'

1. Проверить, что графическая сессия активна.
    - systemctl --user is-active --quiet graphical-session.target
    - systemctl --user is-active --quiet plasma-workspace.target
2. Проверить, что имена юнитов свободны. Установщик ожидает LoadState=not-found, ActiveState=inactive и пустые UnitFileState и FragmentPath.
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --system show --all "$props" ergo-switcher.service
3. Перечитать unit-файлы после установки и проверить, что загружены нужные файлы. Установщик сверяет LoadState=loaded и FragmentPath.
    - sudo -n systemctl --system daemon-reload
    - systemctl --user daemon-reload
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --system show --all "$props" ergo-switcher.service
4. Включить автозапуск и проверить, что он включён. Установщик ожидает вывод enabled.
    - systemctl --user enable ergo-switcher-session.service
    - systemctl --user is-enabled ergo-switcher-session.service
5. Запустить пользовательский юнит и проверить, что оба юнита активны.
    - systemctl --user start ergo-switcher-session.service
    - systemctl --system start ergo-switcher.service — выполняется внутри ExecStart пользовательского юнита.
    - systemctl --user is-active ergo-switcher-session.service
    - systemctl --system is-active ergo-switcher.service
6. Проверить unit-файлы перед удалением. Установщик сверяет FragmentPath с ожидаемым путём. Отсутствие юнита допустимо.
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --system show --all "$props" ergo-switcher.service
7. Выключить автозапуск и проверить, что он выключен. Допустимы disabled, static или отсутствие юнита.
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --user disable ergo-switcher-session.service — если нужно отключить автозапуск.
    - systemctl --user show --all "$props" ergo-switcher-session.service
8. Остановить юниты и проверить, что они остановились. Установщик принимает ActiveState=inactive или failed.
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --user stop ergo-switcher-session.service — если юнит существует. Его ExecStopPost вызывает systemctl --system stop ergo-switcher.service.
    - systemctl --system show --all "$props" ergo-switcher.service
    - sudo -n systemctl --system stop ergo-switcher.service — если системный юнит существует.
    - systemctl --user show --all "$props" ergo-switcher-session.service
    - systemctl --system show --all "$props" ergo-switcher.service
9. Перечитать конфигурацию после удаления файлов.
    - sudo -n systemctl --system daemon-reload
    - systemctl --user daemon-reload
10. Откатить изменения при ошибке установки. Rollback проверяет коды возврата команд.
    - systemctl --user stop ergo-switcher-session.service — если установщик дошёл до попытки start.
    - sudo -n systemctl --system stop ergo-switcher.service — при том же условии.
    - systemctl --user disable ergo-switcher-session.service — если установщик дошёл до попытки enable.
    - systemctl --user daemon-reload — после удаления созданных файлов.
    - sudo -n systemctl --system daemon-reload — после удаления созданных файлов.
