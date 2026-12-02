from __future__ import annotations

import os
from dataclasses import dataclass, field
from enum import Enum
from pathlib import Path
from typing import ClassVar

from ..framework.actions import Action, ActionReadOnly, Command, Run, apply_undo_actions, command_failure
from ..framework.model import CommandCall, Context, Outcome, Privilege, Status

_STATE_FIELDS = (b'LoadState', b'ActiveState', b'UnitFileState', b'FragmentPath')
_MISSING_RESPONSE_CODES = (1, 4)
_STOPPED_STATES = ('inactive', 'failed')


class Manager(Enum):
    USER = '--user'
    SYSTEM = '--system'

    def command(self, *args: str, mutates_system: bool = False) -> Run:
        privilege = Privilege.ROOT if mutates_system and self is Manager.SYSTEM else Privilege.USER
        return Run(Command(['systemctl', self.value, *args], mutates_system), privilege)


@dataclass(frozen=True)
class Unit:
    name: str
    manager: Manager

    def command(self, verb: str, *, mutates_system: bool = False) -> Run:
        return self.manager.command(verb, self.name, mutates_system=mutates_system)

    def show_argv(self) -> list[str]:
        fields = ','.join(field.decode() for field in _STATE_FIELDS)
        return ['systemctl', self.manager.value, 'show', '--all', f'--property={fields}', self.name]


@dataclass(frozen=True)
class UnitState:
    load: str
    active: str
    unit_file_state: str
    fragment_path: Path | None

    @property
    def is_missing(self) -> bool:
        return self.load == 'not-found' and self.fragment_path is None

    @property
    def is_disabled(self) -> bool:
        return self.unit_file_state in ('disabled', 'static') or (self.is_missing and not self.unit_file_state)


def _parse_state(stdout: bytes) -> UnitState | None:
    properties: dict[bytes, bytes] = {}
    for line in stdout.removesuffix(b'\n').split(b'\n'):
        key, separator, value = line.partition(b'=')
        if not separator or key not in _STATE_FIELDS or key in properties:
            return None
        properties[key] = value
    if not properties.get(b'LoadState') or not properties.get(b'ActiveState') or len(properties) != len(_STATE_FIELDS):
        return None
    load, active, unit_file, fragment = (os.fsdecode(properties[key]) for key in _STATE_FIELDS)
    return UnitState(load, active, unit_file, Path(fragment) if fragment else None)


def _read_unit(ctx: Context, unit: Unit, *, is_missing_allowed: bool) -> UnitState:
    output = ctx.executor.run(unit.show_argv())
    state = _parse_state(output.stdout)
    if state is not None and (
        output.return_code == 0
        or (state.is_missing and output.return_code in _MISSING_RESPONSE_CODES and not output.stderr)
    ):
        if state.is_missing:
            ctx.set_command_status(output, Status.MISSING_OK if is_missing_allowed else Status.MISSING)
        return state
    ctx.set_command_status(output, Status.FAILED)
    reason = command_failure(output) if output.return_code != 0 else 'ambiguous or incomplete unit state'
    raise OSError(f'Cannot read {unit.name}: {reason}')


@dataclass
class SystemdAction(Action):
    GHOST_COMMANDS: ClassVar[tuple[str, ...]] = ()
    _undos: list[Action] = field(default_factory=list, init=False)

    def _ghost_commands_for(self, ctx: Context, unit: Unit) -> tuple[CommandCall, ...]:
        return tuple(unit.command(verb, mutates_system=True).ghost_command(ctx) for verb in self.GHOST_COMMANDS)

    def _add_undo(self, action: Action) -> None:
        self._undos.append(action)

    def undo(self, ctx: Context) -> list[Outcome]:
        return apply_undo_actions(self._undos, ctx)


@dataclass
class CheckUnitFree(ActionReadOnly):
    unit: Unit

    def _apply(self, ctx: Context) -> Outcome:
        state = _read_unit(ctx, self.unit, is_missing_allowed=True)
        if state.is_missing and state.active == 'inactive' and not state.unit_file_state:
            return Outcome(Status.OK)
        return Outcome(Status.FAILED, f'systemd already knows {self.unit.name}: {state}')


@dataclass
class CheckUnitFile(SystemdAction):
    unit: Unit
    path: Path
    is_install: bool

    def dry_run(self, ctx: Context) -> Outcome:
        if self.is_install:
            return Outcome(Status.SKIP)
        return self._apply(ctx)

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return (CommandCall.skipped(self.unit.show_argv()),) if self.is_install else ()

    def _apply(self, ctx: Context) -> Outcome:
        state = _read_unit(ctx, self.unit, is_missing_allowed=not self.is_install)
        if not self.is_install and state.is_missing:
            return Outcome(Status.OK)
        if (self.is_install and state.load != 'loaded') or not self._matches_file(state.fragment_path):
            return Outcome(Status.FAILED, f'Expected {self.path}, systemd reports {state.fragment_path} ({state.load})')
        return Outcome(Status.OK)

    def _matches_file(self, fragment: Path | None) -> bool:
        if fragment is None:
            return False
        if fragment == self.path:
            return True
        try:
            return self.path.samefile(fragment)
        except OSError:
            return False


@dataclass
class EnableAutostart(SystemdAction):
    GHOST_COMMANDS = ('enable',)
    unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return self._ghost_commands_for(ctx, self.unit)

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        self._add_undo(self.unit.command('disable', mutates_system=True))
        return self.unit.command('enable', mutates_system=True).apply(ctx)


@dataclass
class StartSwitcherSession(SystemdAction):
    GHOST_COMMANDS = ('start',)
    session_unit: Unit
    system_unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return self._ghost_commands_for(ctx, self.session_unit)

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        self._add_undo(self.system_unit.command('stop', mutates_system=True))
        self._add_undo(self.session_unit.command('stop', mutates_system=True))
        return self.session_unit.command('start', mutates_system=True).apply(ctx)


@dataclass
class DisableAutostart(SystemdAction):
    GHOST_COMMANDS = ('disable',)
    unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return self._ghost_commands_for(ctx, self.unit)

    def dry_run(self, ctx: Context) -> Outcome:
        already_disabled = self._check(ctx)
        return already_disabled if already_disabled is not None else Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        already_disabled = self._check(ctx)
        if already_disabled is not None:
            return already_disabled
        return self.unit.command('disable', mutates_system=True).apply(ctx)

    def _check(self, ctx: Context) -> Outcome | None:
        state = _read_unit(ctx, self.unit, is_missing_allowed=True)
        if state.is_disabled:
            return Outcome(Status.OK if state.is_missing else Status.SKIP)
        return None


@dataclass
class ConfirmAutostartDisabled(SystemdAction):
    unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return (CommandCall.skipped(self.unit.show_argv()),)

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        state = _read_unit(ctx, self.unit, is_missing_allowed=True)
        if not state.is_disabled:
            return Outcome(Status.FAILED, f'Autostart not disabled for {self.unit.name}: {state.unit_file_state}')
        return Outcome(Status.OK)


@dataclass
class StopUnit(SystemdAction):
    GHOST_COMMANDS = ('stop',)
    unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return self._ghost_commands_for(ctx, self.unit)

    def dry_run(self, ctx: Context) -> Outcome:
        if _read_unit(ctx, self.unit, is_missing_allowed=True).is_missing:
            return Outcome(Status.OK)
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        if _read_unit(ctx, self.unit, is_missing_allowed=True).is_missing:
            return Outcome(Status.OK)
        outcome = self.unit.command('stop', mutates_system=True).apply(ctx)
        if outcome.status is Status.FAILED:
            return Outcome(Status.WARNING, outcome.message)
        return outcome


@dataclass
class ConfirmUnitStopped(SystemdAction):
    unit: Unit

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return (CommandCall.skipped(self.unit.show_argv()),)

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        state = _read_unit(ctx, self.unit, is_missing_allowed=True)
        if state.active not in _STOPPED_STATES:
            return Outcome(Status.FAILED, f'Stopping {self.unit.name} was not confirmed: {state.active}')
        return Outcome(Status.OK)
