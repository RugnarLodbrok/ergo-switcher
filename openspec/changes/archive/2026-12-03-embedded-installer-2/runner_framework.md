# Runner framework

Общий интерфейс для планов `install` и `uninstall` из [design.md](design.md). Python используется как псевдокод. Короткие тела методов показывают общие правила выполнения, остальные обозначены `...`.

## Результат шага

`Outcome` передаёт `Runner` статус и, при необходимости, сообщение для вывода. Перечень статусов отражает текущий вывод установщика. Детальные правила выбора статуса остаются открытыми.

```python
class Status(Enum):
    OK = "OK"                    # Команда, проверка или операция выполнена успешно.
    CHECKED = "CHECK OK"          # В dry run проверены предусловия создания или удаления файла.
    MISSING_OK = "MISSING OK"     # Команда подтвердила ожидаемое отсутствие файла или unit.
    SKIP = "SKIP"                # Шаг пропущен в dry run или по условию сценария.
    NEED_ROOT = "SKIP, NEED ROOT"  # Для завершения проверки нужны права root.
    MISSING = "MISSING"            # Команда обнаружила отсутствие ресурса, например требуемого unit или утилиты.
    WARNING = "WARNING"           # Шаг сообщает о проблеме и позволяет продолжить. Использовать только явно в кастомных степах (например systed)
    FAILED = "FAILED"             # Операция или проверка завершилась ошибкой.


@dataclass
class Outcome:
    status: Status
    message: str | None = None
```

## Исполнение команд и вывод

`Executor` запускает команды и проводит аутентификацию для root-доступа. `Report` получает результаты от `Runner`. `Context` создаётся на один запуск и хранит доступные права. Данные конкретного инсталла, например подготовленный текст файлов, может добавить его собственный `Context`.

```python
@dataclass
class CommandOutput:
    return_code: int | None
    stdout: bytes
    stderr: bytes


class Executor:
    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput: ...
    def authenticate(self) -> bool: ...


class Report:
    def step(self, step: Step, outcome: Outcome) -> None: ...
    def undo(self, step: Step, outcome: Outcome) -> None: ...
    def finish(self, success: bool) -> None: ...


@dataclass
class Context:
    executor: Executor  # Прокси текущего шага.
    root_requested: bool = False
    root_available: bool = False
```

`Executor.run()` возвращает код завершения, в том числе ненулевой. Если процесс завершился без кода, `return_code` равен `None`. Ошибку запуска команды `Executor` передаёт вызывающему `Action`, который решает, какой `Outcome` вернуть. В обычном выводе `Report.undo()` вызывается для каждого действия отката. Результат такого действия содержит описание команды или файловой операции в `Outcome.message`.

### Сбор команд для подробного вывода

- `Runner` создаёт новую прокси `Executor` на одно исполнение шага в `apply()` или `dry_run()`. `Action` получает доступ к командам через эту прокси. Все вложенные `Action` используют ту же прокси, поэтому их вызовы попадают в историю шага в порядке исполнения.
- Прокси делегирует `run()` и `authenticate()` исходному `Executor` и всегда записывает фактические попытки запуска, включая аутентификацию и ошибки запуска. История принадлежит экземпляру прокси. Права и подготовленные данные в `Context` сохраняются между шагами.
- После исполнения шага `Runner` передаёт `Outcome` в `Report`. В режиме `-v` он также забирает историю из прокси и передаёт её в `Report`, в том числе при сбое шага.
- Статус вызова по умолчанию — `[OK]` при коде `0` или успешной аутентификации. Ненулевой код, завершение без кода, отказ аутентификации и ошибка запуска дают `[FAILED]`. `Action` может уточнить статус конкретной записи после интерпретации результата. Например, несовпадение ожидаемого stdout даёт `[FAILED]` даже при коде `0`. Статус команды хранится отдельно от итогового `Outcome` шага.
- `[MISSING OK]` используется только для команд, подтвердивших ожидаемое отсутствие файла или unit. Если остальные условия шага выполнены, его `Outcome` имеет статус `[OK]`.
- `Action` может объявить `GHOST_COMMANDS` на уровне класса. В подробном dry run `Report` всегда добавляет их после фактических вызовов со статусом `[SKIP]`, независимо от результата шага.
- На каждый вызов `undo()` создаётся свежая прокси. Все операции внутри этого вызова используют её. В режиме `-v` `Report` получает одну историю команд в порядке исполнения вместе со списком результатов отката и выводит команды одним блоком.

```python
class StepExecutor(Executor):
    def __init__(self, executor):
        self._executor = executor
        self.calls = []

    def run(self, argv, *, as_root=False):
        request = RunRequest(argv=tuple(argv), as_root=as_root)
        return self._invoke(
            request,
            lambda: self._executor.run(argv, as_root=as_root),
            lambda output: output.return_code == 0,
        )

    def authenticate(self):
        return self._invoke(AuthRequest(), self._executor.authenticate, bool)

    def _invoke(self, request, invoke, is_success):
        try:
            result = invoke()
        except OSError as error:
            self.calls.append(CallRecord(request, status=Status.FAILED, error=error))
            raise
        status = Status.OK if is_success(result) else Status.FAILED
        self.calls.append(CallRecord(request, status=status, result=result))
        return result


class Runner:
    def _collect_calls(self, ctx, invoke):
        proxy = StepExecutor(self._executor)
        step_ctx = ctx.for_step(executor=proxy)  # Использует общее состояние запуска.
        result = invoke(step_ctx)
        calls = proxy.calls if self._is_verbose else None
        return result, calls

    def _run_step(self, step, ctx, mode):
        # _execute применяет правила пропуска и переводит OSError в Outcome.
        return self._collect_calls(ctx, lambda step_ctx: self._execute(step, step_ctx, mode))

    def _run_undo(self, step, ctx):
        # _execute_undo вызывает undo() и возвращает список Outcome.
        return self._collect_calls(ctx, lambda step_ctx: self._execute_undo(step, step_ctx))
```

## Action

`Runner` вызывает общий `apply()`, который передаёт управление методу `_apply()` конкретного действия. Повторный `apply()` на том же экземпляре считается ошибкой даже после сбоя `_apply()`. `dry_run()` не расходует экземпляр. Для нового запуска плана создаются свежие экземпляры `Action`.

```python
@dataclass
class Action:
    _apply_started: bool = field(default=False, init=False)

    def dry_run(self, ctx: Context) -> Outcome: ...

    def apply(self, ctx: Context) -> Outcome:
        if self._apply_started:
            raise RuntimeError("Action.apply() already called")
        self._apply_started = True
        return self._apply(ctx)

    def _apply(self, ctx: Context) -> Outcome: ...

    def undo(self, ctx: Context) -> list[Outcome]:
        return []
```

Подклассы задают `dry_run()` и `_apply()`. `undo()` по умолчанию возвращает пустой список. Действие с откатом возвращает один `Outcome` на каждую попытку отката в порядке исполнения. Сбой одной попытки сохраняется в результатах, после чего выполняются остальные.

## План и runner

`Step` задаёт место действия в плане и условия его выполнения. `Plan` хранит порядок шагов и политику отката. `Runner` исполняет план, передаёт результаты в `Report` и возвращает общий результат.

```python
class Mode(Enum):
    DRY_RUN = "dry_run"
    APPLY = "apply"


@dataclass
class Step:
    id: str
    title: str
    action: Action
    requires_prior_mutation: bool = False
    allow_failure: bool = False


@dataclass
class Plan:
    steps: list[Step]
    rollback_on_failure: bool = False
    rollback_finalizers: list[Step] = field(default_factory=list)


class Runner:
    def run(self, plan: Plan, ctx: Context, mode: Mode, report: Report) -> bool: ...
```

1. В `DRY_RUN` runner вызывает `dry_run()`. Шаг с `requires_prior_mutation=True` получает `[SKIP]`. При сбое runner продолжает доступные независимые проверки и учитывает сбой в итоговом результате.
2. В `APPLY` runner вызывает `apply()`. По умолчанию `[FAILED]` останавливает план. `allow_failure=True` позволяет продолжить после сбоя этого шага и учитывает сбой в итоговом результате. `uninstall` использует это для шагов, после которых нужно продолжить удаление.
3. При неуспешном или прерванном `APPLY` план с `rollback_on_failure=True` запускает откат. `install` включает эту настройку, `uninstall` оставляет её выключенной. Runner вызывает `undo()` в обратном порядке для всех шагов, чей `apply()` уже начался, включая шаг со сбоем. Если была хотя бы одна попытка отката, runner затем выполняет `rollback_finalizers` в порядке объявления. Ошибки отката собираются в отчёт, и оставшиеся действия выполняются.

## Run и File

`Run` описывает команду, ожидаемый вывод и действия отката. В dry run команда, меняющая систему, пропускается. При успешном `apply()` шаг регистрирует свои `undo_actions`. Действие, которому нужно подготовить откат до попытки изменения, делает это внутри `_apply()`.

```python
class Privilege(Enum):
    USER = "user"
    ROOT = "root"
    ROOT_IF_AVAILABLE = "root_if_available"


@dataclass
class Command:
    argv: list[str]
    mutates_system: bool = False
    expected_stdout: str | None = None



@dataclass
class Run(Action):
    command: Command
    privilege: Privilege = Privilege.USER
    undo_actions: list[Action] = field(default_factory=list)
    _undo_armed: bool = field(default=False, init=False)

    def dry_run(self, ctx: Context) -> Outcome:
        if self.command.mutates_system:
            return Outcome(Status.SKIP)

        return self._run_command(ctx)

    def _apply(self, ctx: Context) -> Outcome:
        outcome = self._run_command(ctx)
        if outcome.status == Status.OK:
            self._undo_armed = True
        return outcome

    def undo(self, ctx: Context) -> list[Outcome]:
        if not self._undo_armed:
            return []

        return [action.apply(ctx) for action in reversed(self.undo_actions)]

    def _run_command(self, ctx: Context) -> Outcome:
        ...  # Запустить команду с нужными правами и проверить код и stdout.
```

`File` проверяет доступные предусловия в dry run и применяет изменение файла в `apply()`. Для создания файла данные отката собираются перед записью. `Text` может получить готовую строку или прочитать текст из `Context`, когда предыдущий шаг его подготовит.

```python
@dataclass
class Text:
    value: str | Callable[[Context], str]


@dataclass
class RunningExecutable:
    pass


@dataclass
class Create:
    path: Path
    source: Text | RunningExecutable
    chmod: int


@dataclass
class Remove:
    path: Path


@dataclass
class File(Action):
    change: Create | Remove
    privilege: Privilege = Privilege.USER

    def dry_run(self, ctx: Context) -> Outcome: ...
    def _apply(self, ctx: Context) -> Outcome: ...
    def undo(self, ctx: Context) -> list[Outcome]: ...
```

## Базовый класс для systemd

`SystemdAction` хранит действия отката конкретного экземпляра. Подкласс добавляет их через внутренний метод `_add_undo()` перед изменением, которое может потребовать отката даже при сбое. Действия отката возвращают сбой как `Outcome`, поэтому `undo()` собирает все результаты, включая неудачные попытки.

```python
@dataclass
class SystemdAction(Action):
    _undos: list[Action] = field(default_factory=list, init=False)

    def _add_undo(self, action: Action) -> None:
        self._undos.append(action)

    def undo(self, ctx: Context) -> list[Outcome]:
        return [action.apply(ctx) for action in reversed(self._undos)]
```

## Custom steps (systemd)

`Action` возвращает `Outcome` напрямую. Сам класс знает, какую проверку он выполняет и какой статус означает её результат. `Runner` передаёт `Outcome` в `Report` и применяет правила продолжения плана. `allow_failure` влияет на продолжение после `[FAILED]`, сохраняя статус шага. `[WARNING]` явно возвращает сам `Action`.

Примеры покрывают два сценария из [systemctl_calls.md](systemctl_calls.md). При удалении установщик различает сбой команды остановки и невозможность подтвердить итоговое состояние. При установке шаг запуска регистрирует откат до команды и передаёт `Runner` её результат.

`Unit` и `UnitState` описаны в [design.md](design.md). `read_unit(ctx, unit, is_missing_allowed=...)` разбирает `systemctl show` и сообщает об ошибке вызова или разбора через `UnitReadError`. Подтверждённое отсутствие unit приходит в `state.missing`. В блоке `Commands` такое отсутствие получает `[MISSING OK]`, если шаг допускает его, и `[MISSING]`, если шаг требует существующий unit.

```python
def systemctl_mutation(unit: Unit, verb: str) -> Run:
    ...  # Создать свежий Run для systemctl с нужным manager и правами.
```

### Остановка служб перед удалением

#### StopUnit

В обоих режимах проверяет, существует ли unit. При `apply()` ошибка чтения даёт `[FAILED]`, а ошибка самой команды `stop` даёт `[WARNING]`, чтобы план дошёл до подтверждения остановки.

```python
@dataclass
class StopUnit(SystemdAction):
    unit: Unit

    def dry_run(self, ctx: Context) -> Outcome:
        precheck = self._precheck(ctx)
        if precheck is not None:
            return precheck
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        precheck = self._precheck(ctx)
        if precheck is not None:
            return precheck

        outcome = systemctl_mutation(self.unit, "stop").apply(ctx)
        if outcome.status == Status.FAILED:
            # В полном сообщении также будет команда для ручной остановки.
            return Outcome(Status.WARNING, outcome.message)
        return outcome

    def _precheck(self, ctx: Context) -> Outcome | None:
        try:
            state = read_unit(ctx, self.unit, is_missing_allowed=True)
        except UnitReadError as error:
            return Outcome(Status.FAILED, str(error))

        if state.missing:
            return Outcome(Status.OK)
        return None  # Unit существует. Можно переходить к остановке.
```

#### ConfirmUnitStopped

В `apply()` заново читает состояние. Принимает `inactive` и `failed`. Если остановку подтвердить не удалось, возвращает `[FAILED]` и блокирует удаление файлов. В dry run эта проверка зависит от будущей остановки и получает `[SKIP]`.

```python
@dataclass
class ConfirmUnitStopped(SystemdAction):
    unit: Unit

    def dry_run(self, ctx: Context) -> Outcome:
        # Подробный вывод также показывает запланированный systemctl show.
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        try:
            state = read_unit(ctx, self.unit, is_missing_allowed=True)
        except UnitReadError as error:
            return Outcome(Status.FAILED, str(error))

        if state.active not in ("inactive", "failed"):
            return Outcome(Status.FAILED, f"Остановка не подтверждена: {state.active}")
        return Outcome(Status.OK)
```

В `uninstall` план вызывает `StopUnit` для пользовательского, затем для системного unit. После обеих попыток он вызывает `ConfirmUnitStopped` для каждого в том же порядке. `[WARNING]` от `stop` оставляет решение об удалении файлов за этими проверками.

### Запуск сессии и откат установки

`StartSwitcherSession` запускает пользовательский unit. Системный unit запускается через его `ExecStart`. Шаг заранее регистрирует прямые команды `stop` для обоих unit, чтобы откат сработал и после частично успешного запуска.

```python
@dataclass
class StartSwitcherSession(SystemdAction):
    session_unit: Unit
    system_unit: Unit

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        # undo() идёт в обратном порядке. Сначала остановится session_unit.
        self._add_undo(systemctl_mutation(self.system_unit, "stop"))
        self._add_undo(systemctl_mutation(self.session_unit, "stop"))
        return systemctl_mutation(self.session_unit, "start").apply(ctx)
```

При успехе план переходит к отдельным проверкам активности обоих unit через `Run`. При `[FAILED]` план установки запускает откат, включая откат этого шага. Команды `stop` в откате возвращают свои результаты напрямую, и `SystemdAction.undo()` собирает результаты обеих попыток.
