# Design

## Context

Сейчас `tests/installer_cli.rs` запускает готовый бинарник. Подмена команд через `PATH` оставляет `Paths::from_environment()` и проверку UID на стороне хоста. Unit-тесты уже передают `Plan` временные пути и подставной `Executor`, но его реализация запускает часть команд через `Command::new`.

## Goals / Non-Goals

- Тесты сами задают состояние целевых файлов, ответы внешних команд, пользователя и результаты проверок прав.
- Порядок шагов `install` и `uninstall`, зависимости и условия отката видны в декларациях планов.
- Граница рефакторинга проходит по пользовательскому контракту `embedded-installer`, включая CLI, статусы и порядок действий.

## Decisions

### Проверки CLI и dry run

Тесты готового бинарника покрывают корневую справку, справку подкоманд и ошибки аргументов. Сценарий подробного dry run запускает общий `Plan` с временными путями и подставным `Executor`. Тест получает вывод того же `Report`, который использует обычный запуск. Передача тестовых входных данных происходит внутри Rust-тестов. Обычный запуск получает системные пути, UID и потоки вывода через текущую точку входа.

### Сокращения длинных опций

В Rust CLI для `install` и `uninstall` включить `Command::infer_long_args(true)`. Обе подкоманды принимают однозначные префиксы длинных опций, как Python-прототип. Например, `--dry` эквивалентен `--dry-run`, пока префикс `--dry` однозначен.

### Файлы, команды и права

Подставной `Executor` обрабатывает поддерживаемые команды внутри процесса, используя временную файловую систему для состояния, которое нужно проверить после вызова. Сценарий с отказом в доступе задаёт отказ как результат проверки прав для целевого каталога. Сценарии проверки UID передают числовые идентификаторы явно.

### Пути с пробелами

Проверки выбора шага, порядка команд и имитации отказа сопоставляют программу и аргументы по отдельности. Тесты вывода проверяют shell quoting отдельно и включают путь с пробелами. Тесты, проверяющие полный путь в сообщении, получают его из fixture.

### Предлагаемый декларативный формат шагов

Предлагается объявить оба упорядоченных плана в одном месте. Все действия предоставляют `dry_run()` и `apply()`. Действие определяет своё поведение в обоих режимах и свой откат. Шаг задаёт условия выполнения и обработку сбоя.

```text
interface Action {
    dry_run(ctx: Context) -> Outcome
    apply(ctx: Context)   -> Outcome
}

enum Operation {
    Command {
        argv: List<String>,
        mutates_system: bool = False,
        expected_stdout: Option<String> = None,
    },
}

enum FileSource {
    Text(String),
    RunningExecutable,
}

enum FileChange {
    Create { path: PathBuf, source: FileSource, chmod: u32 },
    Remove { path: PathBuf },
}

enum Privilege { User, Root, RootIfAvailable }

Run(
    operation: Operation,
    privilege: Privilege = User,
    undo: List<Action> = []
) implements Action

File(
    change: Create | Remove,
    privilege: Privilege = User
) implements Action

Step {
    id: StepId
    title: Text
    action: Action
    requires_prior_mutation: bool = false
    allow_failure: bool = false
}
```

- В dry run `Command` с `mutates_system: true` получает `[SKIP]`. Файловые операции сами задают свои проверки.
- `requires_prior_mutation: true` означает, что шаг опирается на изменения предыдущих шагов. В dry run он получает `[SKIP]`.
- `sudo -v` выполняется при применении и в dry run с `--root`. Успешная аутентификация открывает доступ к дальнейшим шагам с root-правами. Форму декларации этого шага уточним отдельно.
- `File` в dry run проверяет доступные предусловия создания или удаления. При применении выполняется файловая операция. В обоих видах действий `privilege` по умолчанию равен `User`. Для шага с обязательными root-правами указывается `privilege: Root`. Проверка уже существующего пути может быть доступна обычному пользователю, даже если его изменение требует root.
- В `uninstall` подтверждение остановки служб стоит перед удалением файлов. В apply сбой подтверждения останавливает план, а в dry run файловые шаги проверяют возможность удаления.
- В apply ошибка шага останавливает план по умолчанию. При `allow_failure: true` план продолжается, а ошибка учитывается в итоговом результате.
- `Run` задаёт действия отката через `undo`, которые план регистрирует после успешного `apply()`. `Action`, который может частично изменить систему до возврата ошибки, может зарегистрировать откат до попытки изменения. Так работают `File::Create`, `EnableAutostart` и `StartSwitcherSession`.

Формат, названия типов и поля выше являются предложением. При переносе каждого шага нужно сверить его с текущей логикой в обоих режимах, включая отказы, вывод и откат. Если реальный сценарий не укладывается естественно в предложенную структуру, остановить реализацию декларативного плана. Сообщить пользователю, какой шаг или сценарий расходится с моделью, какое поведение нужно сохранить и какая правка формата могла бы это выразить. Продолжить после согласования.

## Risks / Trade-offs

- Подставной `Executor` может принять неожиданную команду и скрыть регрессию. Сопоставлять ожидаемые команды и аргументы, а на неизвестный вызов завершать тест с ошибкой.
- Перенос dry run может ослабить покрытие формата. Сохранить проверки обычного и подробного вывода, точных статусов, блоков unit и Polkit, диагностики SELinux и отсутствия изменений файлов.


## Статусы

`[ OK ]` - шаг выполнен
`[SKIP]` - шаг пропущен в dry run или по условию сценария, например если автозапуск уже отключён
`[MISSING OK]` — команда подтвердила ожидаемое отсутствие файла или unit. Успешный шаг получает `[OK]`.

## Варианты шагов

Здесь показываем разнообразие шагов. 
пытаемся покрыть все реальные кейсы по одному
root/не root в примерах не разделяем в смысле покрытия

Базовые поля которые далее пропускаются
```pseudocode
Step {
    id: id
    title: title
}
```

псевдокод пишем в стиле питона для новых примеров


### Read-only команда и ожидает код 0

```text
Step {
    action: Run {
        operation: Command([args], mutates_system: false)
    }
}
```

### команда которая меняет стейт окружения и ожидает код 0

```text
Step {
    action: Run {
        operation: Command([args], mutates_system: true)
    }
}
```

### Создание файла

Пользовательский unit из подготовленного текста.

```text
Step {
    action: File {
        change: Create(
            path: session_unit_path,
            source: Text(ctx.unit_contents.session),
            chmod: 0644,
        )
    }
}
```

Бинарник из текущего запущенного исполняемого файла.

```text
Step {
    action: File {
        change: Create(
            path: binary_path,
            source: RunningExecutable,
            chmod: 0755,
        )
        privilege: Root
    }
}
```
`File::Create` работает через команду `install -D` и временный файл
`File::Create` регистрирует откат до вызова `install -D`, чтобы обработать и частичную запись. При откате сначала удаляется целевой файл, если он появился, затем `rmdir` пытается удалить каталоги, которых до вызова не было, от самого глубокого к внешнему. Непустые каталоги сохраняются.


### readonly check after change

```text
Step {
    action: Run {
        operation: Command([args], mutates_system: false, expected_stdout: "EXAMPLE")
    }
    requires_prior_mutation: true
}
```

### Удаление файла с продолжением плана при ошибке

```text
Step {
    action: File {
        change: Remove(path: session_unit_path)
    }
    allow_failure: true
}
```

### Команда с допустимым провалом и ворнингом

```text
Step {
    action: Run {
        operation: Command(
            [args],
            mutates_system: true,
        )
        allow_failure: true,  
        warn_on_failure: true  # todo: move flag inside Run?
    }
}
```

### команда с откатом

```text
Step {
    action: Run {
        operation: Command([args], mutates_system: true)
        undo: [Run {operation: Command([args],mutates_system: true)}]
    }
}
```

### ридноли команда с проверкой стдаута (например статус сервиса)

```text
Step {
    action: Run {operation: Command(
        [args],
        check_stdout: <fn>,
    )},
    requires_prior_mutation: true,
}
```


### Check runtime directory & prepare files content, then write files

```text

Step {
    id: PrepareUnitContents,
    action: PrepareUnitContents,
}

Step {
    action: File {
        change: Create(path: system_unit_path, source: Text(ctx.unit_contents.system), chmod: 0644),
    },
}
```

###  Запуск юнита

```text
Step {
    action: Run {
        operation: Command(
            ["systemctl", "--user", "start", "ergo-switcher-session.service"],
            mutates_system: true,
        ),
        undo: [
            Command(["systemctl", "--user", "stop", "ergo-switcher-session.service"]),
            Command(["systemctl", "--system", "stop", "ergo-switcher.service"]),
        ],
        undo_on_failure: true,
    },
}
```

### проверка юнита перед отключением автостарта и отключение

```text
Step {
    id: ReadSessionUnitState,
    action: Run {
        operation: Command(
            [
                "systemctl", "--user", "show", "--all",
                "--property=LoadState,ActiveState,UnitFileState,FragmentPath",
                "ergo-switcher-session.service",
            ],
            handle_output: (ctx, out: ProcOutput) => {
                result = SysCtlResult(out)
                ctx.autostart_enabled = result.autostart
            },
        ),
    },
}
```

```text
Step {
    id: DisableAutostart,
    when: (ctx) => ctx.needs_autostart_disable,
    action: Run {
        operation: Command(
            ["systemctl", "--user", "disable", "ergo-switcher-session.service"],
            mutates_system: true,
        ),
    },
}
```

todo: понять, и почему не нужен анду


### остановка юнита

```text

Step {
    id: ReadSessionUnitStateBeforeStop,
    action: Run {
        operation: Command(
            [
                "systemctl", "--user", "show", "--all",
                "--property=LoadState,ActiveState,UnitFileState,FragmentPath",
                "ergo-switcher-session.service",
            ],
            handle_output: (ctx, is_dry, out: ProcOutput) => {  # фейл по return_code != 0 происходит до вызова handle_output
                try:
                    result = SysCtlResult(out)  # ProcOutput has fields stderr, stdout, return_code
                except SysCtlParseFailed:
                    return [ERROR]
                if <unit missing>:
                    return [OK]
                ctx.session_unit_is_running = result.is_running
            },            
        ),
    },
}

Step {
    id: StopSessionUnit,
    when: (ctx) => ctx.session_unit_is_running,
    action: Run { 
        operation: Command(  # идея на обсудить. Отнаследоваться на SysctlCommand, и вместо handle_output чтобы был handle_resultю А еще статус не 0 можно обрабатывать как ERROR а не FAILED для systemctl (если нет allow_failure=true)
            ["systemctl", "--user", "stop", "ergo-switcher-session.service"],
            mutates_system: true,
            handle_output: (ctx, is_dry, out: ProcOutput) => {
                try:
                    result = SysCtlResult(out)  # ProcOutput has fields stderr, stdout, return_code
                except SysCtlParseFailed:
                    return [ERROR]  # где-то зафиксировать что ERROR и FAILED останавливают установку, но не обрывают откат. А у uninstall отдельное поведение, обсудить отдельно
                ctx.session_unit_was_stopped 
                if out.status_code == 5:
                    return [MISSING]
                if out.status_code != 0:
                    return [WARNING]
            }
            allow_failure: true
        ),
    },
}

Step {
    id: ConfirmSessionUnitStopped,
    requires_prior_mutation: true,
    action: Run {
        operation: Command(
            [
                "systemctl", "--user", "show", "--all",
                "--property=LoadState,ActiveState,UnitFileState,FragmentPath",
                "ergo-switcher-session.service",
            ],
            handle_output: (ctx, is_dry, out: ProcOutput) => {
                try:
                    result = SysCtlResult(out)  # ProcOutput has fields stderr, stdout, return_code
                except SysCtlParseFailed:
                    return [ERROR]
                if result.active_state != inactive:
                    return [FAILED]
                # - ConfirmSessionUnitStopped принимает и inactive, и failed. После успешной проверки шаг возвращает [OK]. Ошибка чтения состояния или неподтверждённая остановка блокирует удаление. Проверка состояния (src/installer/systemd.rs:156) · Шаг подтверждения (src/installer/plan.rs:543)
            }
        ),
    },
}
```

## Systemd steps

Для переноса сценариев из [systemctl_calls.md](systemctl_calls.md) используются алгоритмы этого раздела. Подразделы «Запуск юнита», «проверка юнита перед отключением автостарта и отключение» и «остановка юнита» в разделе «Варианты шагов» описывают черновой вариант с `Run`.

Каждый общий `Action` получает один `Unit` с именем и `manager` (`User` или `System`). План выбирает unit для каждого вызова. Команды чтения выполняются от пользователя. Изменения в `System` выполняются через `sudo -n`. `StartSwitcherSession` явно описывает сценарий приложения с двумя unit.

Параметр `dry_run` в псевдокоде показывает различия между `Action.dry_run()` и `Action.apply()`. `run_checked(unit, verb)` даёт `[ OK ]` при успехе и `[FAILED]` с причиной при ошибке. `skip_show(unit)` показывает запланированную проверку в подробном выводе и возвращает `[SKIP]`.

В `apply` результат `[FAILED]` останавливает план на описанных ниже шагах. В `install` запускается зарегистрированный откат, в `uninstall` сбой до удаления оставляет файлы на месте. В dry run план продолжает доступные независимые проверки и учитывает ошибки в итоговом результате. `[WARNING]`, `[MISSING]` и `[SKIP]` сами по себе не останавливают план.

Проверки активности target и unit, `daemon-reload`, подтверждение `is-enabled` и команды отката описываются обычным `Run`. Для `is-enabled` ожидается код `0` и `enabled` в stdout после удаления крайних пробельных символов. Проверки активности установленных unit и `is-enabled` после `enable` зависят от предыдущих изменений и пропускаются в dry run.

### Unit и его состояние

```python
class Unit:
    name: str
    manager: Manager  # User или System
```

`read_unit(unit: Unit) -> UnitState` выполняет `systemctl show` и разбирает его вывод. Ошибка чтения или неоднозначный ответ дают `[FAILED]` с причиной. Пустое значение `FragmentPath` представляется как `None`. Свойство `missing` вычисляется из полученных полей.

```python
class UnitState:
    load: str                 # LoadState
    active: str               # ActiveState
    unit_file_state: str      # UnitFileState
    fragment_path: Path | None  # FragmentPath

    @property
    def missing(self) -> bool:
        return self.load == "not-found" and self.fragment_path is None
```

### Проверка свободного имени unit

`install` вызывает `CheckUnitFree` отдельно для пользовательского и системного unit. Проверка выполняется и в dry run.

```python
def CheckUnitFree(unit: Unit) -> Outcome:
    state = read_unit(unit)
    if state.missing and state.active == "inactive" and state.unit_file_state == "":
        return OK
    return failed("systemd уже знает этот unit", state)
```

### Проверка загруженного unit-файла

В `install` оба вызова `CheckUnitFile` идут после `daemon-reload`. В `uninstall` они идут до отключения автозапуска и остановки служб, в том числе в dry run. План передаёт `operation` (`INSTALL` или `UNINSTALL`) и `expected_path`. Если для пользовательского unit путь получить не удалось, соответствующая проверка конфигурации сообщает об ошибке.

```python
def CheckUnitFile(
    unit: Unit,
    expected_path: Path | None,
    operation: InstallerOperation,
    dry_run: bool,
) -> Outcome:
    if operation == INSTALL and dry_run:
        return skip_show(unit)
    if expected_path is None:
        return SKIP

    state = read_unit(unit)
    if operation == UNINSTALL and state.missing:
        return OK
    if operation == INSTALL and state.load != "loaded":
        return failed("systemd не загрузил ожидаемый unit", state)
    if not matches_file(state.fragment_path, expected_path):
        return failed("systemd не подтвердил ожидаемый unit-файл", state)
    return OK
```

`matches_file` принимает совпадающий путь или другой путь к тому же файлу.

### Включение автозапуска

Следующий шаг плана подтверждает включение через `is-enabled`. Откат регистрируется перед `enable` и сохраняется при сбое команды или последующей проверки.

```python
def EnableAutostart(unit: Unit, dry_run: bool) -> Outcome:
    if dry_run:
        return SKIP

    register_rollback(Run(systemctl_call(unit, "disable")))
    return run_checked(unit, "enable")
```

### Запуск сессии приложения

После `StartSwitcherSession` план отдельно проверяет активность пользовательского, затем системного unit. Системный unit запускается через `ExecStart` пользовательского unit.

```python
def StartSwitcherSession(session_unit: Unit, system_unit: Unit, dry_run: bool) -> Outcome:
    if dry_run:
        return SKIP

    register_rollback_in_execution_order([
        Run(systemctl_call(session_unit, "stop")),
        Run(systemctl_call(system_unit, "stop")),
    ])
    return run_checked(session_unit, "start")
```

Обе команды отката регистрируются до попытки `start`. План исполняет только зарегистрированные действия отката в обратном порядке шагов установки. Если установка дошла до `start`, план сначала пытается остановить оба unit, затем отменить автозапуск и удалить созданные файлы. После зарегистрированных действий план вызывает `daemon-reload` для `User`, затем для `System`. При ошибке отдельного действия отката план продолжает остальные действия и выводит список сбоев.

### Отключение автозапуска

`uninstall` вызывает `DisableAutostart`, затем `ConfirmAutostartDisabled` для того же unit. Ошибка `disable` в `apply` останавливает план и выводит подсказку для ручного отключения. Откат для `uninstall` отсутствует.

```python
def autostart_disabled(state: UnitState) -> bool:
    return state.unit_file_state in ("disabled", "static") or (
        state.missing and state.unit_file_state == ""
    )

def DisableAutostart(unit: Unit, dry_run: bool) -> Outcome:
    state = read_unit(unit)
    if autostart_disabled(state):
        return OK if state.missing else SKIP
    if dry_run:
        return SKIP
    return run_checked(unit, "disable")

def ConfirmAutostartDisabled(unit: Unit, dry_run: bool) -> Outcome:
    if dry_run:
        return skip_show(unit)
    state = read_unit(unit)
    if not autostart_disabled(state):
        return failed("systemd не подтвердил отключение автозапуска", state)
    return OK
```

`DisableAutostart` возвращает `[SKIP]` и в `apply`, если существующий unit уже в состоянии `disabled` или `static`.

### Остановка служб перед удалением

План вызывает `StopUnit` для пользовательского, затем системного unit. После обеих попыток план вызывает `ConfirmUnitStopped` для каждого в том же порядке. В `apply` файлы удаляются только после `[OK]` на обоих шагах подтверждения. В dry run выполняются доступные проверки удаления файлов.

```python
def StopUnit(unit: Unit, dry_run: bool) -> Outcome:
    state = read_unit(unit)
    if state.missing:
        return OK
    if dry_run:
        return SKIP

    result = run_systemctl(unit, "stop")
    if result.failed:  # Команду не удалось выполнить или она завершилась ошибкой.
        return warning_with_manual_stop_hint(result)
    return OK

def ConfirmUnitStopped(unit: Unit, dry_run: bool) -> Outcome:
    if dry_run:
        return skip_show(unit)
    state = read_unit(unit)
    if state.active not in ("inactive", "failed"):
        return failed("systemd не подтвердил остановку", state)
    return OK
```

`StopUnit` пытается остановить существующий unit при любом `ActiveState`. Ошибка команды `stop` даёт `[WARNING]` и позволяет дойти до проверок. Ошибка чтения состояния даёт `[FAILED]`. При остановке пользовательского unit его `ExecStopPost` также пытается остановить системный unit. Отдельный `StopUnit` для системного unit остаётся в плане.
