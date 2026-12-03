from __future__ import annotations

import os
import pwd
import re
import stat
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import quote_from_bytes

from ..framework.actions import Action, ActionReadOnly
from ..framework.files import path_exists
from ..framework.model import Context, Outcome, Status

SYSTEM_PATH = '/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin'
BINARY_PATH = Path('/usr/local/bin/ergo-switcher')
SYSTEM_UNIT_PATH = Path('/etc/systemd/system/ergo-switcher.service')
POLKIT_PATH = Path('/etc/polkit-1/rules.d/49-ergo-switcher.rules')
SESSION_NAME = 'ergo-switcher-session.service'
TEMPLATES = Path(__file__).resolve().parents[2] / 'src/installer/templates'
DEFAULT_EXECUTABLE = TEMPLATES.parents[2] / 'target/release/ergo-switcher'


@dataclass(frozen=True)
class Paths:
    session: Path
    binary: Path = BINARY_PATH
    system: Path = SYSTEM_UNIT_PATH
    polkit: Path = POLKIT_PATH


@dataclass
class InstallerContext(Context):
    user: str = ''
    contents: dict[str, str] = field(default_factory=dict)
    selinux_tool_missing: str | None = None
    is_selinux_available: bool = False


def current_user() -> str:
    if os.getuid() == 0 or os.geteuid() == 0:
        raise ValueError('Run as a regular user. The installer invokes sudo when needed.')
    user = pwd.getpwuid(os.getuid()).pw_name
    if not re.fullmatch(r'[A-Za-z_][A-Za-z_0-9-]*', user):
        raise ValueError(f'Unsupported account name for a systemd unit: {user}')
    return user


def paths_from_environment() -> Paths:
    value = os.environ.get('XDG_CONFIG_HOME')
    if not value:
        home = os.environ.get('HOME')
        value = str(Path(home) / '.config') if home else None
    config = _existing_directory(value, 'XDG_CONFIG_HOME or HOME/.config')
    return Paths(config / 'systemd/user' / SESSION_NAME)


def _existing_directory(value: str | None, label: str) -> Path:
    if not value:
        raise ValueError(f'{label} is unset or empty')
    path = Path(value)
    if not path.is_absolute() or not path.is_dir():
        raise ValueError(f'{label} must name an existing absolute directory: {path}')
    return path


def _systemd_string(value: str) -> str:
    escapes = {ord('%'): '%%', ord('"'): '\\"', ord('\\'): '\\\\'}
    parts = []
    for byte in os.fsencode(value):
        if byte in escapes:
            parts.append(escapes[byte])
        elif 32 <= byte <= 126:
            parts.append(chr(byte))
        else:
            parts.append(f'\\x{byte:02x}')
    return '"' + ''.join(parts) + '"'


def _prepare_contents(user: str) -> dict[str, str]:
    runtime = _existing_directory(os.environ.get('XDG_RUNTIME_DIR'), 'XDG_RUNTIME_DIR')
    bus = os.environ.get('DBUS_SESSION_BUS_ADDRESS')
    if not bus:
        bus = 'unix:path=' + quote_from_bytes(os.fsencode(runtime / 'bus'), safe='_-/.*').replace('~', '%7E')
    system = (TEMPLATES / 'ergo-switcher.service').read_text(encoding='utf-8')
    polkit = (TEMPLATES / '49-ergo-switcher.rules').read_text(encoding='utf-8')
    return {
        'session': (TEMPLATES / SESSION_NAME).read_text(encoding='utf-8'),
        'system': system.format(
            user=user,
            xdg_runtime_dir_assignment=_systemd_string(f'XDG_RUNTIME_DIR={runtime}'),
            dbus_session_bus_address_assignment=_systemd_string(f'DBUS_SESSION_BUS_ADDRESS={bus}'),
        ),
        'polkit': polkit.format(user=user),
    }


@dataclass
class PrepareUnitContents(ActionReadOnly):
    def _apply(self, ctx: InstallerContext) -> Outcome:
        try:
            ctx.contents = _prepare_contents(ctx.user)
        except ValueError as error:
            return Outcome(Status.FAILED, str(error))
        return Outcome(Status.OK)


@dataclass
class CheckDesktop(ActionReadOnly):
    def _apply(self, ctx: Context) -> Outcome:
        desktop = os.environ.get('XDG_CURRENT_DESKTOP', '').split(':')
        if os.environ.get('XDG_SESSION_TYPE') != 'wayland' or 'KDE' not in desktop:
            return Outcome(Status.FAILED, 'An active KDE Wayland session is required')
        return Outcome(Status.OK)


@dataclass
class CheckOwner(Action):
    path: Path

    def dry_run(self, ctx: InstallerContext) -> Outcome:
        try:
            return self._apply(ctx)
        except PermissionError:
            if not ctx.is_root_available:
                return Outcome(Status.NEED_ROOT)
            raise

    def _apply(self, ctx: InstallerContext) -> Outcome:
        if not path_exists(ctx, self.path, as_root=ctx.is_root_available):
            return Outcome(Status.OK)
        if ctx.is_root_available:
            output = ctx.executor.run(['cat', '--', str(self.path)], as_root=True)
            if output.return_code != 0:
                return Outcome(Status.FAILED, f'Cannot read {self.path}')
            contents = output.stdout.decode(errors='replace')
        else:
            contents = self.path.read_text(encoding='utf-8')
        if self._owner(contents) != [ctx.user]:
            return Outcome(Status.FAILED, f'Cannot confirm User={ctx.user} in {self.path}')
        return Outcome(Status.OK)

    def _owner(self, contents: str) -> list[str]:
        section = ''
        owners = []
        for line in contents.splitlines():
            line = line.strip()
            if line.startswith('[') and line.endswith(']'):
                section = line[1:-1]
            key, separator, value = line.partition('=')
            if section == 'Service' and separator and key.strip() == 'User':
                owners.append(value.strip())
        return owners


def require_executable(path: Path) -> None:
    if not stat.S_ISREG(path.stat().st_mode) or not os.access(path, os.X_OK):
        raise ValueError(f'Expected an executable regular file: {path}')
