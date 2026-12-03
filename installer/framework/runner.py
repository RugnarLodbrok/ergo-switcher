from __future__ import annotations

import os
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, field
from enum import Enum
from shlex import join
from typing import NamedTuple, Protocol, TextIO
from unicodedata import category, east_asian_width

from .actions import Action, FileContent
from .model import SUDO_PREFIX, CommandCall, Context, Outcome, Status, StepExecutor

_STATUS_SEPARATOR = '... '
_DEFAULT_TERMINAL_COLUMNS = 80
_GREEN = 32
_YELLOW = 33
_RED = 31
_SUDO_COLOR = '\x1b[38;5;172m'
_DIM = '\x1b[2m'
_RESET_FOREGROUND = '\x1b[39m'
_RESET_COLOR = '\x1b[0m'
_FRAME_START = '┌─ '
_FRAME_LINE = '│ '
_FRAME_END = '└─'
_COMMANDS_TITLE = 'Commands'
_ROLLBACK_SEPARATOR = '---ROLLBACK---'
_STATUS_COLORS = {
    Status.OK: _GREEN,
    Status.CHECKED: _GREEN,
    Status.MISSING_OK: _GREEN,
    Status.SKIP: _GREEN,
    Status.NEED_ROOT: _YELLOW,
    Status.MISSING: _YELLOW,
    Status.WARNING: _YELLOW,
    Status.FAILED: _RED,
}


def _terminal_columns(stream: TextIO) -> int:
    try:
        return os.get_terminal_size(stream.fileno()).columns or _DEFAULT_TERMINAL_COLUMNS
    except OSError:
        return _DEFAULT_TERMINAL_COLUMNS


def _display_width(line: str) -> int:
    return sum(
        2 if east_asian_width(char) in ('W', 'F') else 1
        for char in line.expandtabs()
        if category(char) not in ('Mn', 'Me', 'Cf', 'Cc')
    )


class Mode(Enum):
    DRY_RUN = 'dry_run'
    APPLY = 'apply'


@dataclass(frozen=True)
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


class StepDetails(NamedTuple):
    calls: Sequence[CommandCall]
    ghosts: Sequence[CommandCall]
    file: FileContent | None


class Report(Protocol):
    def step(self, step: Step, outcome: Outcome) -> None: ...
    def undo(self, step: Step, outcome: Outcome) -> None: ...
    def finish(self, success: bool) -> None: ...

    def verbose_step(self, step: Step, outcome: Outcome, details: StepDetails) -> None:
        self.step(step, outcome)

    def verbose_undo(self, step: Step, outcomes: Sequence[Outcome], calls: Sequence[CommandCall]) -> None:
        for outcome in outcomes:
            self.undo(step, outcome)


class ConsoleReport(Report):
    def __init__(self, mode: Mode, stdout: TextIO, stderr: TextIO) -> None:
        self._mode = mode
        self._stdout = stdout
        self._stderr = stderr
        self._needs_root = False
        self._has_reported_rollback = False
        is_terminal = stdout.isatty()
        self._columns = _terminal_columns(stdout) if is_terminal else None
        self._is_color = is_terminal and not os.environ.get('NO_COLOR') and os.environ.get('TERM') not in (
            None, '', 'dumb',
        )

    def step(self, step: Step, outcome: Outcome) -> None:
        self._needs_root |= outcome.status is Status.NEED_ROOT
        self._print_status(step.title, outcome.status)
        if outcome.message and outcome.status in (Status.FAILED, Status.WARNING):
            print(outcome.message, file=self._stderr)

    def undo(self, step: Step, outcome: Outcome) -> None:
        label = f'Rollback: {step.title}'
        if outcome.message:
            label = f'{label} ({outcome.message})'
        self._print_status(label, outcome.status)

    def verbose_step(self, step: Step, outcome: Outcome, details: StepDetails) -> None:
        self.step(step, outcome)
        calls = [*details.calls, *details.ghosts]
        if calls:
            self._print_commands(calls)
        if details.file is not None:
            self._print_file(details.file)

    def verbose_undo(self, step: Step, outcomes: Sequence[Outcome], calls: Sequence[CommandCall]) -> None:
        if not self._has_reported_rollback:
            print(_ROLLBACK_SEPARATOR, file=self._stdout)
            self._has_reported_rollback = True
        if not calls:
            super().verbose_undo(step, outcomes, calls)
            return
        print(f'Rollback: {step.title}', file=self._stdout)
        self._print_commands(calls)
        for outcome in outcomes:
            if outcome.message and outcome.status in (Status.FAILED, Status.WARNING):
                print(outcome.message, file=self._stderr)

    def _print_commands(self, calls: Sequence[CommandCall]) -> None:
        self._print_frame(_COMMANDS_TITLE, (self._command_line(call) for call in calls))

    def _command_line(self, call: CommandCall) -> str:
        line = self._format_status(join(call.argv), call.status, prefix=_FRAME_LINE)
        if self._is_color and call.argv[:len(SUDO_PREFIX)] == SUDO_PREFIX:
            sudo = join(SUDO_PREFIX)
            line = line.replace(sudo, f'{_SUDO_COLOR}{sudo}{_RESET_FOREGROUND}', 1)
        return line

    def _print_file(self, content: FileContent) -> None:
        lines = (f'{_FRAME_LINE}{line}' if line else _FRAME_LINE.rstrip() for line in content.text.splitlines())
        self._print_frame(str(content.path), lines)

    def _print_frame(self, title: str, lines: Iterable[str]) -> None:
        start, end = (_DIM, _RESET_COLOR) if self._is_color else ('', '')
        print(f'{start}{_FRAME_START}{title}', file=self._stdout)
        for line in lines:
            print(line, file=self._stdout)
        print(f'{_FRAME_END}{end}', file=self._stdout)

    def _print_status(self, description: str, status: Status) -> None:
        print(self._format_status(description, status), file=self._stdout)

    def _format_status(self, description: str, status: Status, *, prefix: str = '') -> str:
        label = status.value
        gap = ' '
        if self._columns is not None:
            suffix_width = len(f'{_STATUS_SEPARATOR}[{label}]')
            status_column = max(0, self._columns - len(prefix) - suffix_width)
            last_line = description.rsplit('\n', 1)[-1]
            padding = status_column - _display_width(last_line)
            gap = ' ' * padding if padding > 0 else '\n' + prefix + ' ' * status_column
        if self._is_color:
            reset = _RESET_FOREGROUND if prefix else _RESET_COLOR
            label = f'\x1b[{_STATUS_COLORS[status]}m{label}{reset}'
        description = prefix + description.replace('\n', f'\n{prefix}')
        return f'{description}{gap}{_STATUS_SEPARATOR}[{label}]'

    def finish(self, success: bool) -> None:
        if success and self._needs_root:
            print('Add --root to check paths that require elevated privileges.', file=self._stdout)
        print(file=self._stdout)
        if self._mode is Mode.DRY_RUN:
            print('Dry run complete.' if success else 'Dry run failed.', file=self._stdout)
        else:
            print('Operation complete.' if success else 'Operation failed.', file=self._stdout)


class Runner:
    def __init__(self, *, is_verbose: bool = False) -> None:
        self._is_verbose = is_verbose

    def run(
        self, plan: Plan, ctx: Context, mode: Mode, report: Report,
        *, is_interrupted: Callable[[], bool] | None = None,
    ) -> bool:
        applied_steps: list[Step] = []
        success = True
        for step in plan.steps:
            if mode is Mode.APPLY:
                if is_interrupted and is_interrupted():
                    success = False
                    break
                applied_steps.append(step)
            outcome = self._run_step(step, ctx, mode, report)
            if outcome.status is Status.FAILED:
                success = False
                if mode is Mode.APPLY and not step.allow_failure:
                    break
        if mode is Mode.APPLY:
            if is_interrupted and is_interrupted():
                success = False
            if not success and plan.rollback_on_failure:
                self._rollback(plan, applied_steps, ctx, report)
        report.finish(success)
        return success

    def _run_step(self, step: Step, ctx: Context, mode: Mode, report: Report) -> Outcome:
        with ctx.step_executor() as proxy:
            outcome = self._execute(step, ctx, mode)
            if self._is_verbose:
                ghosts = step.action.ghost_commands(ctx, outcome) if mode is Mode.DRY_RUN else ()
                details = StepDetails(proxy.calls, ghosts, step.action.file_content(ctx))
                report.verbose_step(step, outcome, details)
            else:
                report.step(step, outcome)
        return outcome

    def _execute(self, step: Step, ctx: Context, mode: Mode) -> Outcome:
        try:
            if mode is Mode.APPLY:
                return step.action.apply(ctx)
            if step.requires_prior_mutation:
                return Outcome(Status.SKIP)
            return step.action.dry_run(ctx)
        except OSError as error:
            return Outcome(Status.FAILED, str(error))

    def _rollback(self, plan: Plan, applied_steps: list[Step], ctx: Context, report: Report) -> None:
        has_attempted_undo = False
        for step in reversed(applied_steps):
            with ctx.step_executor() as proxy:
                outcomes = self._execute_undo(step, ctx)
                has_attempted_undo |= bool(outcomes)
                if outcomes or (self._is_verbose and proxy.calls):
                    self._report_undo(step, outcomes, proxy, report)
        if has_attempted_undo:
            for step in plan.rollback_finalizers:
                with ctx.step_executor() as proxy:
                    outcome = self._execute(step, ctx, Mode.APPLY)
                    self._report_undo(step, [outcome], proxy, report)

    def _execute_undo(self, step: Step, ctx: Context) -> list[Outcome]:
        try:
            return step.action.undo(ctx)
        except OSError as error:
            return [Outcome(Status.FAILED, str(error))]

    def _report_undo(
        self, step: Step, outcomes: Sequence[Outcome], proxy: StepExecutor, report: Report,
    ) -> None:
        if self._is_verbose:
            report.verbose_undo(step, outcomes, proxy.calls)
        else:
            for outcome in outcomes:
                report.undo(step, outcome)
