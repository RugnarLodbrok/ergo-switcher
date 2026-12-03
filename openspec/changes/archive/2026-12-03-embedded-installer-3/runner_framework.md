# Runner framework

## Decisions

### Граница `Runner framework`

```text
installer scenario
  builds Plan -> ordered Step -> Action
                 Runner -> runs Action with Context -> StepExecutor -> Executor
                        -> sends outcomes and details to Report
```

`Plan` хранит порядок и политику исполнения. `Step` даёт действию идентификатор, заголовок и параметры исполнения. `Action` определяет проверки, изменение состояния и действия отката. Сценарий собирает план из общих действий (`Run`, `Authenticate`, `CheckDestination`, `File`) и собственных действий. Данные сценария в `Context` доступны между шагами. `Runner` применяет общие правила исполнения, поэтому один и тот же порядок действий виден в объявлениях плана для dry run и apply.

```python
class Step:
    id: str
    title: str
    action: Action
    requires_prior_mutation: bool = False
    allow_failure: bool = False

class Plan:
    steps: list[Step]
    rollback_on_failure: bool = False
    rollback_finalizers: list[Step]  # По умолчанию пустой список на каждый план.

class Outcome:
    status: Status
    message: str | None = None

class Action:
    def dry_run(self, ctx) -> Outcome: ...
    def apply(self, ctx) -> Outcome:
        require_first_apply(self)  # Помечает экземпляр до вызова _apply.
        return self._apply(ctx)
    def _apply(self, ctx) -> Outcome: ...
    def undo(self, ctx) -> list[Outcome]: return []
    def ghost_commands(self, ctx, outcome) -> list[CommandCall]: return []
    def file_content(self, ctx) -> FileContent | None: return None

class ActionReadOnly(Action):
    def dry_run(self, ctx) -> Outcome:
        return self._apply(ctx)
```

Для очередного apply сценарий создаёт свежий план со свежими экземплярами действий. Попытка повторно применить тот же экземпляр считается ошибкой программирования, даже если его первый apply завершился сбоем. Dry run сохраняет возможность применить действие позже. `ActionReadOnly` переиспользует одну проверку в обоих режимах.

### Исполнение плана и откат

```python
def run(plan, ctx, mode, report, is_interrupted) -> bool:
    entered = []
    success = True
    for step in plan.steps:
        if mode == APPLY:
            if is_interrupted():
                success = False
                break
            entered.append(step)

        outcome = run_step(step, ctx, mode, report)
        if outcome.status == FAILED:
            success = False
            if mode == APPLY and not step.allow_failure:
                break

    if mode == APPLY:
        if is_interrupted():
            success = False
        if not success and plan.rollback_on_failure:
            rollback(entered, plan.rollback_finalizers, ctx, report)
    report.finish(success)
    return success
```

- `run_step` вызывает `Action.apply()` в apply и `Action.dry_run()` в dry run. В dry run шаг с `requires_prior_mutation=True` получает `[SKIP]` без вызова `dry_run()`. Доступные независимые проверки после `[FAILED]` продолжаются. Ошибка системной операции, которую действие передало наружу, преобразуется в `[FAILED]` на границе шага.
- `allow_failure` сохраняет `[FAILED]` и позволяет продолжить apply. Итог плана остаётся неуспешным. `[WARNING]` действие возвращает явно. Сам по себе этот статус сохраняет возможность успешного завершения.
- Источник прерывания передаёт вызывающий код. В apply `Runner` проверяет его между шагами и перед завершением, включая прерывание во время последнего действия. После возврата текущего действия откат выполняется по общей политике плана.

Откат после частично выполненного шага

1. `Runner` вызывает `undo()` у всех шагов, в которые вошёл в apply, в обратном порядке. Шаг, который завершился сбоем, входит в этот список.
2. `Action` хранит данные своего отката. Действие, которое может частично изменить систему до сбоя, подготавливает откат до попытки изменения. Каждая попытка отката возвращает свой `Outcome`. Если системная ошибка вышла из `undo()`, `Runner` записывает `[FAILED]` и продолжает откат.
3. Если хотя бы один `undo()` вернул результат попытки, `Runner` выполняет `rollback_finalizers` в порядке объявления. Итог плана остаётся неуспешным, даже если весь откат прошёл успешно.

### Команды, права и подробный отчёт

```python
class CommandOutput:
    return_code: int | None
    stdout: bytes
    stderr: bytes

class Executor:
    def run(self, argv: list[Arg], *, as_root=False) -> CommandOutput: ...
    def authenticate(self) -> bool: ...

class Context:
    executor: Executor
    is_root_requested: bool = False
    is_root_available: bool = False
    executable: OpenFile | None = None
    def set_command_status(self, output, status): ...

class InstallerContext(Context):
    # Дополнительное состояние сценария, например подготовленный текст unit.
    ...

class StepDetails:
    calls: list[CommandCall]
    ghosts: list[CommandCall]
    file: FileContent | None

class Report:
    def step(self, step, outcome): ...
    def verbose_step(self, step, outcome, details: StepDetails):
        self.step(step, outcome)
    def undo(self, step, outcome): ...
    def verbose_undo(self, step, outcomes, calls):
        for outcome in outcomes:
            self.undo(step, outcome)
    def finish(self, success): ...
```

- Сценарий расширяет `Context` своими данными, а `Runner` и общие `Action` используют базовый интерфейс. `InstallerContext` показывает эту связь в псевдокоде. Способ выразить её типами Rust остаётся решением реализации.
- В `argv` программа и каждый аргумент передаются отдельным элементом. `Arg` обозначает нативное значение аргумента, включая пути с пробелами и пути вне UTF-8, которые поддерживает действующий Rust installer. Shell quoting применяется для отображения. `CommandOutput` хранит stdout и stderr как байты и код завершения, если он есть. Ошибка запуска доступна отдельно от ненулевого кода.
- `Runner` предоставляет свежий `StepExecutor` на один шаг, один вызов `undo()` или один `rollback_finalizer`. Вложенные действия используют ту же прокси. Она записывает попытки запуска и аутентификации, включая ошибки запуска, в порядке вызовов. Для команд с повышением прав в истории используется фактический `sudo -n --`.
- `CommandCall` хранит аргументы и статус конкретного вызова, а также его результат или ошибку запуска. Код `0` и успешная аутентификация дают `[OK]`, прочие результаты по умолчанию дают `[FAILED]`. `Action` может уточнить статус конкретного вызова после проверки вывода. Два одинаковых результата команд сохраняют независимые статусы. `[MISSING OK]` относится к команде, подтвердившей допустимое отсутствие ресурса. Шаг при этом может завершиться `[OK]`.
- В подробном dry run `Action.ghost_commands(ctx, outcome)` определяет запланированные вызовы после получения `Outcome`, в том числе при `[SKIP]` из-за `requires_prior_mutation` и при `[FAILED]`. `Runner` передаёт их после фактических вызовов с `[SKIP]`. Так `Action` может показать будущую команду изменения после фактической проверки, даже когда проверка вернула ошибку. В apply отчёт содержит фактические вызовы.
- `ConsoleReport` показывает один блок `Commands` на шаг или вызов отката, если есть команды. Отчёт показывает подготовленный текст создаваемого текстового файла, в том числе в dry run при занятом пути. При подробном откате перед первой строкой один раз выводится `---ROLLBACK---`.
- `ConsoleReport` выравнивает статусы по правому краю терминала и переносит `... [STATUS]` на следующую строку, когда он не помещается. При перенаправлении stdout формат компактный и без цвета. `NO_COLOR` с непустым значением, пустой, отсутствующий или равный `dumb` `TERM` отключают цвет в терминале, сохраняя выравнивание. При цветном выводе подробные блоки приглушены, а `sudo -n --` выделяется цветом ANSI 172.

### Общие действия и DSL

```python
class Command:
    argv: list[Arg]
    mutates_system: bool = False
    expected_stdout: str | None = None

class Run(Action):
    command: Command
    privilege: Privilege = USER
    undo_actions: list[Action]  # По умолчанию пустой список на каждое действие.

# Примеры независимых деклараций шагов.
Step("auth", "Authenticate with sudo", Authenticate())
Step("verify", "Verify state after write",
     Run(Command(["tool", "state"], expected_stdout="ready")),
     requires_prior_mutation=True)
Step("create", "Create file", File(Create(path, Text(prepared_text), 0o644), ROOT))
Step("remove", "Remove file", File(Remove(path), ROOT), allow_failure=True)
```

- `Authenticate` вызывает `sudo -v` в apply и в dry run с запросом root. Результат выставляет `is_root_available`. Отказ или отмена аутентификации даёт `[FAILED]` с обычными правилами продолжения плана. В сценариях Ergo Switcher apply останавливается, а dry run продолжает доступные проверки и возвращает неуспешный результат. Dry run без запроса root отмечает шаг `[SKIP]`. Для `Privilege.USER` команды идут от пользователя, для `ROOT` выбирается root, для `ROOT_IF_AVAILABLE` выбор зависит от `is_root_available`. В dry run `Run` пропускает команды с `mutates_system=True` и возвращает `[SKIP, NEED ROOT]` для read-only команд с `ROOT`, когда аутентификация недоступна.
- `Run` проверяет код и, если указан `expected_stdout`, сравнивает его с результатом `stdout.strip().decode(errors="replace")`. При несовпадении помечает `[FAILED]` и шаг, и эту команду. `Run` активирует `undo_actions` после успешного apply и исполняет их в обратном порядке. Сбой отдельного `undo_action` фиксируется в его `Outcome`, после чего выполняются остальные действия отката.
- `CheckDestination` проверяет занятость пути отдельным шагом, включая существующую ссылку с отсутствующей целью. В dry run `File(Create(...))` независимо проверяет права записи и прохода в ближайший существующий родительский каталог. Поэтому занятый путь может дать `[FAILED]` на одном шаге и `[CHECK OK]` на другом. `File(Remove(...))` проверяет доступные условия удаления файла. Если обычный пользователь может подтвердить отсутствие файла, шаг получает `[OK]` даже с `Privilege.ROOT`. Проверка, требующая недоступных прав, даёт `[SKIP, NEED ROOT]`.
- `Create` содержит путь, режим доступа и источник. `Text` принимает готовую строку или функцию от `Context`. `OpenFile` обозначает открытый файл. `RunningExecutable` читает байты из `Context.executable`. Перед записью `File` повторно проверяет занятость пути и подготавливает откат. При откате удаляет целевой файл и пытается удалить каталоги, которых до записи не было, от внутреннего к внешнему. Непустые каталоги сохраняются. Детали подготовки файла и реализации файловых операций остаются внутри `File`.

## Risks / Trade-offs

- Потеря связи между `Action` и отдельной попыткой запуска затруднит диагностику. Тесты `StepExecutor` проверяют независимость записей, уточнение статуса и сохранение ошибок запуска.
- Ошибка в порядке отката может оставить частичные изменения. Тесты `Runner` используют подставные `Action`, `Executor` и `Report` и проверяют откат шага со сбоем, порядок действий и finalizers, продолжение после ошибки отката и прерывание. Тесты `File` отдельно проверяют независимые проверки dry run и очистку после частичной записи.
