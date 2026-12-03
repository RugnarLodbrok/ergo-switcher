# Сценарии Ergo Switcher

Сценарий готовит `InstallerContext`, строит `Plan` и передаёт его в [Runner framework](runner_framework.md). Ниже Python-подобный DSL показывает порядок и параметры шагов рабочего прототипа. В сниппетах `Step(id, …)` опущен только `title`. Правила исполнения шагов, отката и отчёта задаёт `Runner`. [Планы прототипа](../../../installer_prototype/main/plans.py)

## Входные данные сценария

| Поле `Paths` | Целевой путь |
|---|---|
| `binary` | `/usr/local/bin/ergo-switcher` |
| `system` | `/etc/systemd/system/ergo-switcher.service` |
| `session` | `<config>/systemd/user/ergo-switcher-session.service` |
| `polkit` | `/etc/polkit-1/rules.d/49-ergo-switcher.rules` |

- Для `<config>` прототип берёт непустой `XDG_CONFIG_HOME` или `$HOME/.config`. Оба сценария требуют существующий абсолютный каталог. Ошибка выбора каталога сейчас возникает до `Runner.run()`, в том числе в dry run.
- Имя пользователя берётся по реальному UID. Прототип отклоняет запуск, если реальный или эффективный UID равен 0, и проверяет, что имя подходит для подстановки в шаблоны (`[A-Za-z_][A-Za-z_0-9-]*`).
- Для `install` `Context.executable` получает открытый файл запущенного ELF до запуска плана. Для `uninstall` сценарий выбирает шаг для установленного бинарника при построении плана.
- `InstallerContext` дополняет `Context` именем пользователя, подготовленным текстом файлов и результатом проверки SELinux. В dry run и apply шаги используют одни и те же целевые пути и экземпляр контекста в пределах одного запуска.
- Открытие исходного бинарника во встроенной команде, блокировка, обработчик Ctrl+C и поведение при ошибке `XDG_CONFIG_HOME` описаны в [разделе интеграции](integration.md).

[Подготовка контекста](../../../installer_prototype/main/environment.py) · [Запуск прототипа](../../../installer_prototype/main/__main__.py)

## Общий DSL для systemd

```python
class Manager(Enum):
    USER = "--user"
    SYSTEM = "--system"

    def command(self, *args, mutates_system=False):
        privilege = ROOT if self is Manager.SYSTEM and mutates_system else USER
        return Run(Command(["systemctl", self.value, *args], mutates_system), privilege)

class Unit:
    name: str
    manager: Manager

    def command(self, verb, *, mutates_system=False):
        return self.manager.command(verb, self.name, mutates_system=mutates_system)

def units(paths):
    return Unit(paths.session.name, Manager.USER), Unit(paths.system.name, Manager.SYSTEM)

def reload_step(manager, *, allow_failure=False):
    return Step(f"reload-{manager.name}", …,
                manager.command("daemon-reload", mutates_system=True),
                allow_failure=allow_failure)
```

`read_unit(ctx, unit, is_missing_allowed=…)` вызывает `systemctl <manager> show --all --property=LoadState,ActiveState,UnitFileState,FragmentPath <unit>` от обычного пользователя. Ответ должен содержать ровно по одной строке `имя=значение` для каждого из четырёх полей. Дополнительные строки, неизвестные поля и пустые значения `LoadState` или `ActiveState` считаются ошибкой. Отсутствие unit определяется по `LoadState=not-found` и пустому `FragmentPath`. Корректный ответ принимается с кодом `0`, а при подтверждённом отсутствии также с кодом `1` или `4` и пустым stderr. Подтверждённое отсутствие получает статус команды `[MISSING OK]` либо `[MISSING]` в зависимости от `is_missing_allowed`. Сбой запуска или неприемлемый ответ приводит к `[FAILED]` на шаге. [Реализация systemd](../../../installer_prototype/main/systemd.py)

## Install

```python
def install_plan(paths):
    session, system = units(paths)
    binary_file = File(Create(paths.binary, RunningExecutable(), 0o755), ROOT)
    system_file = File(Create(paths.system, Text(lambda ctx: ctx.contents["system"]), 0o644), ROOT)
    session_file = File(Create(paths.session, Text(lambda ctx: ctx.contents["session"]), 0o644))
    polkit_file = File(Create(paths.polkit, Text(lambda ctx: ctx.contents["polkit"]), 0o644), ROOT)

    return Plan([
        Step("contents", …, PrepareUnitContents()),
        Step("desktop", …, CheckDesktop()),
        Step("graphical-session.target", …,
             Manager.USER.command("is-active", "--quiet", "graphical-session.target")),
        Step("plasma-workspace.target", …,
             Manager.USER.command("is-active", "--quiet", "plasma-workspace.target")),
        Step("qdbus", …, FindQdbus()),
        Step(f"free-{session.name}", …, CheckUnitFree(session)),
        Step(f"free-{system.name}", …, CheckUnitFree(system)),
        Step(f"check-{paths.session}", …, CheckDestination(paths.session)),
        Step("auth", …, Authenticate()),
        Step(f"check-{paths.binary}", …, CheckDestination(paths.binary, ROOT)),
        Step(f"check-{paths.system}", …, CheckDestination(paths.system, ROOT)),
        Step(f"check-{paths.polkit}", …, CheckDestination(paths.polkit, ROOT)),
        Step("selinux", …, CheckSelinux(paths.binary)),
        Step(f"create-{paths.binary}", …, binary_file),
        Step(f"create-{paths.system}", …, system_file),
        Step(f"create-{paths.session}", …, session_file),
        Step(f"create-{paths.polkit}", …, polkit_file),
        Step("label", …, LabelSelinux(paths.binary)),
        Step("verify-label", …, LabelSelinux(paths.binary, is_verify=True)),
        Step("verify-system", …, Run(Command(["systemd-analyze", "verify", paths.system])),
             requires_prior_mutation=True),
        Step("verify-session", …, Run(Command(["systemd-analyze", "--user", "verify", paths.session])),
             requires_prior_mutation=True),
        reload_step(Manager.SYSTEM),
        reload_step(Manager.USER),
        Step("check-session", …, CheckUnitFile(session, paths.session, is_install=True)),
        Step("check-system", …, CheckUnitFile(system, paths.system, is_install=True)),
        Step("enable", …, EnableAutostart(session)),
        Step("enabled", …, Run(Command(["systemctl", "--user", "is-enabled", session.name],
                                       expected_stdout="enabled")),
             requires_prior_mutation=True),
        Step("start", …, StartSwitcherSession(session, system)),
        Step(f"active-{session.name}", …, session.command("is-active"), requires_prior_mutation=True),
        Step(f"active-{system.name}", …, system.command("is-active"), requires_prior_mutation=True),
    ], rollback_on_failure=True,
       rollback_finalizers=[reload_step(Manager.USER), reload_step(Manager.SYSTEM)])
```

### Проверки, подготовка файлов и SELinux

- `PrepareUnitContents` в обоих режимах проверяет `XDG_RUNTIME_DIR` как существующий абсолютный каталог и готовит текст обоих systemd unit и правила Polkit. Для адреса D-Bus берёт непустой `DBUS_SESSION_BUS_ADDRESS` либо формирует `unix:path=` из пути `<runtime>/bus` с percent-encoding. В системном unit assignments `XDG_RUNTIME_DIR` и `DBUS_SESSION_BUS_ADDRESS` заключаются в кавычки. Знак `%` удваивается, кавычки и обратная косая черта экранируются, байты вне печатного ASCII записываются как `\xNN`. `File` получает подготовленный текст через `Text`.
- `CheckDesktop` требует `XDG_SESSION_TYPE=wayland` и элемент `KDE` в списке `XDG_CURRENT_DESKTOP`, разделённом двоеточиями. `FindQdbus` проверяет `qdbus-qt6`, `qdbus6` и `qdbus` в `PATH` службы, заданном сценарием (`/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`).
- `CheckUnitFree` принимает отсутствие unit при `ActiveState=inactive` и пустом `UnitFileState`. Пользовательский путь проверяется до аутентификации. Пути бинарника, системного unit и правила Polkit проверяются после неё. В dry run проверки занятости и прав родительского каталога остаются независимыми.
- `CheckSelinux` ищет `matchpathcon` от пользователя и, если аутентификация доступна, `restorecon` от root. Подтверждённое отсутствие утилиты отмечается на команде как `[MISSING]` и сохраняется в контексте. Шаг проверки при этом успешен. Сбой проверки доступности даёт `[FAILED]`. Если утилиты доступны для проверки, `matchpathcon -- <binary>` от пользователя определяет доступность политики. Ненулевой код означает, что шаги маркировки будут пропущены. Завершение без кода даёт `[FAILED]`. Успешная проверка политики без аутентификации даёт `[SKIP, NEED ROOT]`.
- `LabelSelinux` при доступной политике и аутентификации выполняет `restorecon <binary>` от root, затем отдельный шаг выполняет `matchpathcon -V -- <binary>` от пользователя. Ошибка любой команды в apply запускает откат. Если утилита отсутствует, шаг применения метки даёт `[WARNING]`, а шаг проверки метки пропускается. Dry run показывает обе команды как запланированные вызовы.

[Окружение и подстановки](../../../installer_prototype/main/environment.py) · [SELinux](../../../installer_prototype/main/selinux.py)

### Запуск и откат

`CheckUnitFile` после `daemon-reload` в apply требует `LoadState=loaded` и совпадения `FragmentPath` с ожидаемым путём или идентичности файла. В dry run эта проверка пропускается, а `systemctl show` попадает в запланированные вызовы.

```python
class EnableAutostart(SystemdAction):
    def _apply(self, ctx):
        self._add_undo(self.unit.command("disable", mutates_system=True))
        return self.unit.command("enable", mutates_system=True).apply(ctx)

class StartSwitcherSession(SystemdAction):
    def _apply(self, ctx):
        # undo() выполняет зарегистрированные действия в обратном порядке.
        self._add_undo(self.system_unit.command("stop", mutates_system=True))
        self._add_undo(self.session_unit.command("stop", mutates_system=True))
        return self.session_unit.command("start", mutates_system=True).apply(ctx)
```

`EnableAutostart` и `StartSwitcherSession` в dry run пропускаются и показывают запланированные команды `enable` и `start`. В apply пользовательский unit запускает системный через `ExecStart`. Следующие шаги подтверждают активность обоих unit.

Сценарий сбоя после попытки запуска

1. `Runner` запускает откат, в который уже входит `StartSwitcherSession`. Шаг пытается остановить пользовательский unit, затем системный.
2. Откат `EnableAutostart` отключает автозапуск. Откат файловых действий удаляет созданные файлы в обратном порядке и очищает созданные ими пустые каталоги.
3. `rollback_finalizers` вызывают `daemon-reload` сначала у пользовательского, затем у системного manager. Сбой отдельного действия отката сохраняется в отчёте. Остальные действия выполняются.

## Uninstall

```python
def uninstall_plan(paths, source):
    session, system = units(paths)
    return Plan([
        Step("check-session", …, CheckUnitFile(session, paths.session, is_install=False)),
        Step("check-system", …, CheckUnitFile(system, paths.system, is_install=False)),
        Step("auth", …, Authenticate()),
        Step("owner", …, CheckOwner(paths.system)),
        Step("disable", …, DisableAutostart(session)),
        Step("disabled", …, ConfirmAutostartDisabled(session)),
        Step(f"stop-{session.name}", …, StopUnit(session)),
        Step(f"stop-{system.name}", …, StopUnit(system)),
        Step(f"stopped-{session.name}", …, ConfirmUnitStopped(session)),
        Step(f"stopped-{system.name}", …, ConfirmUnitStopped(system)),
        Step("remove-session", …, File(Remove(paths.session)), allow_failure=True),
        Step("remove-system", …, File(Remove(paths.system), ROOT), allow_failure=True),
        Step("remove-polkit", …, File(Remove(paths.polkit), ROOT), allow_failure=True),
        remove_binary_step(paths.binary, source),
        reload_step(Manager.SYSTEM, allow_failure=True),
        reload_step(Manager.USER, allow_failure=True),
    ])
```

### Выбор шага для бинарника

Выбор выполняется в обоих режимах при построении плана, раньше аутентификации и любых шагов. Ошибка чтения, неподходящий тип файла или разные контрольные суммы завершают запуск до передачи плана в `Runner`.

```python
def remove_binary_step(path, source):
    removal = Step("remove-binary", …, File(Remove(path), ROOT), allow_failure=True)
    if lstat_reports_missing(path):
        return removal
    with open_regular_file(path) as installed:
        running = source.unwrap_or_raise()
        if same_file(running, installed):
            return Step("keep-binary", …, KeepInstalledBinary())  # Всегда SKIP.
        require_equal(sha256(running), sha256(installed))
    return removal
```

`same_file` сравнивает устройство и inode по метаданным открытых файлов. Запуск через ссылку на установленный бинарник сохраняет его. Когда файлы различаются, SHA-256 читается из тех же дескрипторов. Если установленный путь отсутствует, обычный шаг `File(Remove(...))` подтверждает отсутствие файла и возвращает `[OK]`, а дескриптор запущенного ELF для выбора шага не требуется.

### Проверки перед остановкой и удалением

- `CheckUnitFile` допускает отсутствующий unit, а для найденного сверяет `FragmentPath` с путём сценария либо проверяет идентичность файла. Проверка выполняется и в dry run. `CheckOwner` допускает отсутствие системного файла, а в существующем файле требует ровно одну директиву `User=` в секции `[Service]` со значением текущего пользователя. При доступной аутентификации файл читается от root. В dry run обычный пользователь проверяет доступный файл, а отказ в доступе даёт `[SKIP, NEED ROOT]`.
- `DisableAutostart` сначала читает состояние в обоих режимах. Состояние `disabled` или `static`, либо отсутствующий unit с пустым `UnitFileState`, означает, что отключение не требуется. Шаг возвращает `[OK]` для отсутствующего unit и `[SKIP]` для существующего. Иначе в apply выполняется `disable`. `ConfirmAutostartDisabled` в apply заново читает состояние и требует одно из тех же условий. Ошибка `disable` или неподтверждённое отключение останавливают apply.
- `StopUnit` читает состояние в обоих режимах. Отсутствующий unit даёт `[OK]`. Для существующего unit apply пытается выполнить `stop` при любом `ActiveState`. Ошибка чтения состояния даёт `[FAILED]`. Ошибка запуска или выполнения `stop` даёт `[WARNING]`, и план доходит до подтверждений. Оба `ConfirmUnitStopped` в apply повторно читают состояние. Только `inactive` и `failed` позволяют пройти проверку. Если хотя бы одна проверка даёт `[FAILED]`, до файловых шагов apply не доходит.
- В подробном dry run `DisableAutostart` и `StopUnit` показывают запланированные команды после фактического `show`, даже при пропуске мутации по состоянию unit или при ошибке чтения. Шаги подтверждения отключения и остановки показывают запланированный `show`, а файловые шаги выполняют доступные проверки удаления.
- Ошибка отдельного удаления файла или `daemon-reload` учитывается в итоговом результате, а оставшиеся шаги продолжаются. `uninstall` не включает откат и удаляет только перечисленные компоненты.

[Действия systemd](../../../installer_prototype/main/systemd.py) · [Проверка владельца](../../../installer_prototype/main/environment.py) · [План удаления](../../../installer_prototype/main/plans.py)
