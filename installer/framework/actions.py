from __future__ import annotations

from abc import ABC, abstractmethod
from dataclasses import dataclass, field
from pathlib import Path
from shlex import join
from typing import NamedTuple, final

from .model import SUDO_AUTH, CommandCall, CommandOutput, Context, Outcome, Privilege, Status


class FileContent(NamedTuple):
    path: Path
    text: str


@dataclass
class Action(ABC):
    _is_apply_started: bool = field(default=False, init=False)

    @abstractmethod
    def dry_run(self, ctx: Context) -> Outcome: ...

    def apply(self, ctx: Context) -> Outcome:
        if self._is_apply_started:
            raise RuntimeError('Action.apply() already called')
        self._is_apply_started = True
        return self._apply(ctx)

    @abstractmethod
    def _apply(self, ctx: Context) -> Outcome: ...

    def undo(self, ctx: Context) -> list[Outcome]:
        return []

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return ()

    def file_content(self, ctx: Context) -> FileContent | None:
        return None


class ActionReadOnly(Action):
    @final
    def dry_run(self, ctx: Context) -> Outcome:
        return self._apply(ctx)


@dataclass
class Authenticate(Action):
    def dry_run(self, ctx: Context) -> Outcome:
        if not ctx.is_root_requested:
            return Outcome(Status.SKIP)
        return self._authenticate(ctx)

    def _apply(self, ctx: Context) -> Outcome:
        return self._authenticate(ctx)

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return (CommandCall(SUDO_AUTH, Status.SKIP),) if outcome.status is Status.SKIP else ()

    def _authenticate(self, ctx: Context) -> Outcome:
        ctx.is_root_available = ctx.executor.authenticate()
        if not ctx.is_root_available:
            return Outcome(Status.FAILED, 'sudo authentication failed or was cancelled')
        return Outcome(Status.OK)


@dataclass(frozen=True)
class Command:
    argv: list[str]
    mutates_system: bool = False
    expected_stdout: str | None = None


def command_failure(output: CommandOutput) -> str:
    detail = output.stderr.decode(errors='replace').strip()
    if detail:
        return detail
    if output.return_code is None:
        return 'Command terminated without an exit code'
    return f'Command exited with status {output.return_code}'


@dataclass
class Run(Action):
    command: Command
    privilege: Privilege = Privilege.USER
    undo_actions: list[Action] = field(default_factory=list)
    _is_undo_armed: bool = field(default=False, init=False)

    def dry_run(self, ctx: Context) -> Outcome:
        if self.command.mutates_system:
            return Outcome(Status.SKIP)
        if self.privilege is Privilege.ROOT and not ctx.is_root_available:
            return Outcome(Status.NEED_ROOT)
        return self._run_command(ctx)

    def _apply(self, ctx: Context) -> Outcome:
        outcome = self._run_command(ctx)
        if outcome.status is Status.OK:
            self._is_undo_armed = True
        return outcome

    def undo(self, ctx: Context) -> list[Outcome]:
        if not self._is_undo_armed:
            return []
        return apply_undo_actions(self.undo_actions, ctx)

    def ghost_command(self, ctx: Context) -> CommandCall:
        return CommandCall.skipped(self.command.argv, as_root=self.privilege.use_root(ctx))

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        if outcome.status in (Status.SKIP, Status.NEED_ROOT):
            return (self.ghost_command(ctx),)
        return ()

    def _run_command(self, ctx: Context) -> Outcome:
        description = join(self.command.argv)
        try:
            output = ctx.executor.run(self.command.argv, as_root=self.privilege.use_root(ctx))
        except OSError as error:
            return Outcome(Status.FAILED, f'{description}: {error}')
        if output.return_code != 0:
            return Outcome(Status.FAILED, f'{description}: {command_failure(output)}')
        expected = self.command.expected_stdout
        actual = output.stdout.strip().decode(errors='replace')
        if expected is not None and actual != expected:
            ctx.set_command_status(output, Status.FAILED)
            return Outcome(Status.FAILED, f'{description}: expected {expected!r}, got {actual!r}')
        return Outcome(Status.OK, description)


def apply_undo_actions(actions: list[Action], ctx: Context) -> list[Outcome]:
    outcomes = []
    for action in reversed(actions):
        try:
            outcomes.append(action.apply(ctx))
        except OSError as error:
            outcomes.append(Outcome(Status.FAILED, str(error)))
    return outcomes
