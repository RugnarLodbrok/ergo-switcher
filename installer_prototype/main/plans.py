from __future__ import annotations

import hashlib
import shutil
from dataclasses import dataclass
from pathlib import Path

from ..framework.actions import ActionReadOnly, Authenticate, Command, Run
from ..framework.files import CheckDestination, Create, File, Remove, RunningExecutable, Text
from ..framework.model import Context, Outcome, Privilege, Status
from ..framework.runner import Plan, Step
from .environment import CheckDesktop, CheckOwner, InstallerContext, Paths, PrepareUnitContents, SYSTEM_PATH
from .selinux import CheckSelinux, LabelSelinux
from .systemd import (
    CheckUnitFile, CheckUnitFree, ConfirmAutostartDisabled, ConfirmUnitStopped, DisableAutostart,
    EnableAutostart, Manager, StartSwitcherSession, StopUnit, Unit,
)

_SESSION_TARGETS = ('graphical-session.target', 'plasma-workspace.target')
_QDBUS_NAMES = ('qdbus-qt6', 'qdbus6', 'qdbus')
_FILE_MODE = 0o644
_BINARY_MODE = 0o755


@dataclass
class FindQdbus(ActionReadOnly):
    def _apply(self, ctx: Context) -> Outcome:
        for name in _QDBUS_NAMES:
            if shutil.which(name, path=SYSTEM_PATH):
                return Outcome(Status.OK)
        return Outcome(Status.FAILED, f'Cannot find qdbus in {SYSTEM_PATH}')


@dataclass
class KeepInstalledBinary(ActionReadOnly):
    def _apply(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)


def _remove_binary_step(path: Path, source: Path) -> Step:
    removal = Step('remove-binary', f'Remove {path}', File(Remove(path), Privilege.ROOT), allow_failure=True)
    try:
        path.lstat()
    except FileNotFoundError:
        return removal
    if not path.is_file():
        raise ValueError(f'Cannot read {path} as a regular file')
    if not source.is_file():
        raise ValueError('Supply a path to the executable with --binary')
    if source.samefile(path):
        return Step('keep-binary', f'Keep the installed executable {path}', KeepInstalledBinary())
    if _digest(source) != _digest(path):
        raise ValueError(f'This binary differs from the installed one: {path}')
    return removal


def _digest(path: Path) -> bytes:
    with path.open('rb') as binary:
        return hashlib.file_digest(binary, 'sha256').digest()


def _units(paths: Paths) -> tuple[Unit, Unit]:
    return Unit(paths.session.name, Manager.USER), Unit(paths.system.name, Manager.SYSTEM)


def _reload_steps(*managers: Manager, allow_failure: bool = False) -> list[Step]:
    return [
        Step(f'reload-{manager.name}', f'Reload systemd ({manager.name.lower()})',
             manager.command('daemon-reload', mutates_system=True), allow_failure=allow_failure)
        for manager in managers
    ]


def _file_actions(paths: Paths) -> list[File]:
    def system_text(ctx: InstallerContext) -> str:
        return ctx.contents['system']

    def session_text(ctx: InstallerContext) -> str:
        return ctx.contents['session']

    def polkit_text(ctx: InstallerContext) -> str:
        return ctx.contents['polkit']

    return [
        File(Create(paths.binary, RunningExecutable(), _BINARY_MODE), Privilege.ROOT),
        File(Create(paths.system, Text(system_text), _FILE_MODE), Privilege.ROOT),
        File(Create(paths.session, Text(session_text), _FILE_MODE)),
        File(Create(paths.polkit, Text(polkit_text), _FILE_MODE), Privilege.ROOT),
    ]


def _check_destination(file: File) -> Step:
    path = file.change.path
    return Step(f'check-{path}', f'Check that the destination is free: {path}', CheckDestination(path, file.privilege))


def install_plan(paths: Paths) -> Plan:
    session, system = _units(paths)
    files = _file_actions(paths)
    steps = [
        Step('contents', 'Check XDG_RUNTIME_DIR and prepare unit files', PrepareUnitContents()),
        Step('desktop', 'Check for an active KDE Wayland session', CheckDesktop()),
        *(Step(target, f'Check that {target} is active', Manager.USER.command('is-active', '--quiet', target))
          for target in _SESSION_TARGETS),
        Step('qdbus', 'Find qdbus in the service PATH', FindQdbus()),
        *(Step(f'free-{unit.name}', f'Check that {unit.name} is free', CheckUnitFree(unit))
          for unit in (session, system)),
        _check_destination(files[2]),
        Step('auth', 'Authenticate with sudo', Authenticate()),
        *(_check_destination(file) for file in files if file.privilege is Privilege.ROOT),
        Step('selinux', 'Check SELinux labeling availability', CheckSelinux(paths.binary)),
        *(Step(f'create-{file.change.path}', f'Create {file.change.path}', file) for file in files),
        Step('label', 'Apply SELinux label', LabelSelinux(paths.binary)),
        Step('verify-label', 'Verify SELinux label', LabelSelinux(paths.binary, is_verify=True)),
        Step('verify-system', f'Verify {system.name}', Run(Command(['systemd-analyze', 'verify', str(paths.system)])),
             requires_prior_mutation=True),
        Step('verify-session', f'Verify {session.name}',
             Run(Command(['systemd-analyze', '--user', 'verify', str(paths.session)])), requires_prior_mutation=True),
        *_reload_steps(Manager.SYSTEM, Manager.USER),
        Step('check-session', f'Check loaded unit file {session.name}', CheckUnitFile(session, paths.session, True)),
        Step('check-system', f'Check loaded unit file {system.name}', CheckUnitFile(system, paths.system, True)),
        Step('enable', f'Enable {session.name}', EnableAutostart(session)),
        Step('enabled', f'Confirm autostart for {session.name}',
             Run(Command(['systemctl', Manager.USER.value, 'is-enabled', session.name], expected_stdout='enabled')),
             requires_prior_mutation=True),
        Step('start', f'Start {session.name}', StartSwitcherSession(session, system)),
        *(Step(f'active-{unit.name}', f'Confirm {unit.name} is active', unit.command('is-active'),
               requires_prior_mutation=True) for unit in (session, system)),
    ]
    return Plan(steps, rollback_on_failure=True, rollback_finalizers=_reload_steps(Manager.USER, Manager.SYSTEM))


def uninstall_plan(paths: Paths, source: Path) -> Plan:
    session, system = _units(paths)
    return Plan([
        Step('check-session', f'Check loaded unit file {session.name}', CheckUnitFile(session, paths.session, False)),
        Step('check-system', f'Check loaded unit file {system.name}', CheckUnitFile(system, paths.system, False)),
        Step('auth', 'Authenticate with sudo', Authenticate()),
        Step('owner', f'Check User= in {paths.system}', CheckOwner(paths.system)),
        Step('disable', f'Disable {session.name}', DisableAutostart(session)),
        Step('disabled', f'Confirm autostart disabled for {session.name}', ConfirmAutostartDisabled(session)),
        *(Step(f'stop-{unit.name}', f'Stop {unit.name}', StopUnit(unit)) for unit in (session, system)),
        *(Step(f'stopped-{unit.name}', f'Confirm {unit.name} stopped', ConfirmUnitStopped(unit))
          for unit in (session, system)),
        Step('remove-session', f'Remove {paths.session}', File(Remove(paths.session)), allow_failure=True),
        Step('remove-system', f'Remove {paths.system}', File(Remove(paths.system), Privilege.ROOT), allow_failure=True),
        Step('remove-polkit', f'Remove {paths.polkit}', File(Remove(paths.polkit), Privilege.ROOT), allow_failure=True),
        _remove_binary_step(paths.binary, source),
        *_reload_steps(Manager.SYSTEM, Manager.USER, allow_failure=True),
    ])
