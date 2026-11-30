import json
import os
import pwd
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unicodedata
from contextlib import nullcontext
from pathlib import Path
from typing import List, Optional

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path('/usr/local/bin/ergo-switcher')
SYSTEM_UNIT = Path('/etc/systemd/system/ergo-switcher.service')
USER_UNIT = Path.home() / '.config/systemd/user/ergo-switcher-session.service'
POLKIT = Path('/etc/polkit-1/rules.d/49-ergo-switcher.rules')
SYSTEM_NAME = 'ergo-switcher.service'
USER_NAME = 'ergo-switcher-session.service'
SYSTEM_PATH = '/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin'
QDBUS_NAMES = ('qdbus-qt6', 'qdbus6', 'qdbus')
RELEASE_BINARY = Path('target/release/ergo-switcher')
STATUS_OK = 'OK'
STATUS_CHECK_OK = 'CHECK OK'
STATUS_FAILED = 'FAILED'
STATUS_SKIP = 'SKIP'
STATUS_SKIP_NEED_ROOT = 'SKIP, NEED ROOT'
STATUS_UNIT_ABSENT = 'SKIPPED, UNIT ABSENT'
STATUS_COLORS = {
    STATUS_OK: '\033[32m',
    STATUS_CHECK_OK: '\033[32m',
    STATUS_FAILED: '\033[31m',
    STATUS_SKIP: '\033[32m',
    STATUS_SKIP_NEED_ROOT: '\033[33m',
    STATUS_UNIT_ABSENT: '\033[33m',
}


def _components(is_install: bool = True) -> tuple[tuple[Path, bool], ...]:
    if not is_install:
        return (USER_UNIT, False), (SYSTEM_UNIT, True), (POLKIT, True), (BINARY, True)
    return (BINARY, True), (SYSTEM_UNIT, True), (USER_UNIT, False), (POLKIT, True)


def _display_width(line: str) -> int:
    width = 0
    for character in line.expandtabs():
        if unicodedata.category(character) in ('Mn', 'Me', 'Cf'):
            continue
        width += 2 if unicodedata.east_asian_width(character) in ('W', 'F') else 1
    return width


def _color_status(status: str) -> str:
    if sys.stdout.isatty() and not os.environ.get('NO_COLOR') and os.environ.get('TERM') != 'dumb':
        return f'{STATUS_COLORS[status]}{status}\033[0m'
    return status


def _print_status(description: str, status: str) -> None:
    padding = ' ' if status == STATUS_OK else ''
    suffix = f'... [{padding}{status}{padding}]'
    separator = ' '
    if sys.stdout.isatty():
        status_column = shutil.get_terminal_size().columns - len(suffix)
        gap = status_column - _display_width(description.rsplit('\n', 1)[-1])
        separator = ' ' * gap if gap > 0 else '\n' + ' ' * max(status_column, 0)
    suffix = f'... [{padding}{_color_status(status)}{padding}]'
    print(f'{description}{separator}{suffix}', flush=True)


def _command_description(args: List[str]) -> str:
    return f'[cmd]: {shlex.join(args)}'


def _file_description(action: str, path: Path, is_privileged: bool) -> str:
    owner = 'root' if is_privileged else 'user'
    return f'[{action} as {owner}]: {path}'


def _run(args: List[str], check: bool = True) -> subprocess.CompletedProcess:
    try:
        return subprocess.run(args, check=check, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    except OSError as error:
        if check:
            raise
        return subprocess.CompletedProcess(args, 127, '', str(error))


def _run_command(
    args: List[str], check: bool = True, *, description: Optional[str] = None,
) -> subprocess.CompletedProcess:
    if description is None:
        description = _command_description(args)
    try:
        result = _run(args, check=check)
    except (OSError, subprocess.CalledProcessError):
        _print_status(description, STATUS_FAILED)
        raise
    status = STATUS_FAILED if not check and result.returncode else STATUS_OK
    _print_status(description, status)
    return result


def _systemctl(*args: str, user: bool = False, check: bool = True) -> subprocess.CompletedProcess:
    command = ['systemctl', '--user' if user else '--system', *args]
    if not check:
        return _run(command, check=False)
    return _run_command(command)


def _path_exists(path: Path, is_privileged: bool) -> bool:
    if not is_privileged:
        return os.path.lexists(path)
    script = 'if [ -e "$1" ] || [ -L "$1" ]; then exit 0; else exit 3; fi'
    result = _run(['sudo', 'sh', '-c', script, 'sh', str(path)], check=False)
    if result.returncode == 0:
        return True
    if result.returncode == 3:
        return False
    raise RuntimeError(f'Cannot check {path}: {result.stderr.strip()}')


def _check_invocation() -> None:
    if os.geteuid() == 0 or 'SUDO_USER' in os.environ:
        if os.environ.get('ERGO_SWITCHER_INSTALL_ALLOW_SUDO') == '1':
            raise RuntimeError('NOT IMPLEMENTED')
        raise RuntimeError('Run make without sudo; the installer invokes sudo when needed.')


def _policy_available() -> bool:
    if not shutil.which('restorecon') or not shutil.which('matchpathcon'):
        print('Cannot check SELinux policy: restorecon or matchpathcon is unavailable.')
        return False
    return _run(['matchpathcon', str(BINARY)], check=False).returncode == 0


def _find_qdbus() -> str:
    for name in QDBUS_NAMES:
        executable = shutil.which(name, path=SYSTEM_PATH)
        if executable:
            return executable
    raise RuntimeError(
        f'No qdbus executable found; tried {", ".join(QDBUS_NAMES)} in system service PATH={SYSTEM_PATH}'
    )


def _check_systemd_managers() -> None:
    _systemctl('show-environment', user=True)
    _systemctl('show-environment')


def _check_install_environment() -> None:
    binary = ROOT / RELEASE_BINARY
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise RuntimeError(f'Build the executable {RELEASE_BINARY} first.')
    print(f'qdbus executable: {_find_qdbus()}')
    if os.environ.get('XDG_SESSION_TYPE') != 'wayland' or 'KDE' not in os.environ.get('XDG_CURRENT_DESKTOP', '').split(':'):
        raise RuntimeError('An active KDE Wayland session is required.')
    _check_systemd_managers()
    for target in ('graphical-session.target', 'plasma-workspace.target'):
        _systemctl('is-active', '--quiet', target, user=True)


def _check_install_units() -> None:
    for name, user in ((SYSTEM_NAME, False), (USER_NAME, True)):
        for verb in ('is-active', 'is-enabled', 'is-failed'):
            result = _systemctl(verb, name, user=user, check=False)
            if result.returncode == 0:
                raise RuntimeError(f'{name} has existing {verb} state; resolve it before installation.')
            if result.returncode not in (1, 3, 4):
                raise RuntimeError(f'Cannot determine {name} state: {result.stderr.strip()}')


def _preflight(is_dry_run: bool = False) -> bool:
    _check_install_environment()
    if not is_dry_run and _path_exists(USER_UNIT, False):
        raise RuntimeError(f'Installation path already exists: {USER_UNIT}')
    _check_install_units()
    is_policy_available = _policy_available()
    if is_dry_run:
        return is_policy_available
    _authenticate()
    for path, is_privileged in _components():
        if is_privileged and _path_exists(path, is_privileged):
            raise RuntimeError(f'Installation path already exists: {path}')
    return is_policy_available


def _authenticate(is_skipped: bool = False) -> None:
    command = ['sudo', '-v']
    description = _command_description(command)
    if is_skipped:
        _print_status(description, STATUS_SKIP)
        return
    try:
        subprocess.run(command, check=True)
    except KeyboardInterrupt:
        _print_status(description, STATUS_FAILED)
        raise RuntimeError('sudo authentication was cancelled.') from None
    except (OSError, subprocess.CalledProcessError):
        _print_status(description, STATUS_FAILED)
        raise
    _print_status(description, STATUS_OK)


def _authorize_dry_run_root(use_root: bool, failures: list[str]) -> bool:
    try:
        _authenticate(is_skipped=not use_root)
    except (RuntimeError, OSError, subprocess.CalledProcessError) as error:
        failures.append(str(error))
        return False
    return use_root


def _contents() -> tuple:
    user = pwd.getpwuid(os.getuid()).pw_name
    if any(c in user for c in '\n\r%'):
        raise RuntimeError('Unsupported username for systemd unit.')
    system = f'''[Unit]
Description=Ergo Switcher

[Service]
Type=simple
User={user}
SupplementaryGroups=input
Environment=DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{os.getuid()}/bus
Environment=XDG_RUNTIME_DIR=/run/user/{os.getuid()}
Environment=PATH={SYSTEM_PATH}
ExecStart={BINARY} --xdg-from-user-systemd
SuccessExitStatus=75
RestartForceExitStatus=75
'''
    session = f'''[Unit]
Description=Ergo Switcher graphical session
Requisite=graphical-session.target
After=graphical-session.target
PartOf=graphical-session.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=systemctl --system start {SYSTEM_NAME}
ExecStopPost=systemctl --system stop {SYSTEM_NAME}

[Install]
WantedBy=xdg-desktop-autostart.target
'''
    rule = f'''polkit.addRule(function(action, subject) {{
    if (action.id == "org.freedesktop.systemd1.manage-units" &&
        subject.user == {json.dumps(user, ensure_ascii=True)} &&
        action.lookup("unit") == "{SYSTEM_NAME}" &&
        (action.lookup("verb") == "start" || action.lookup("verb") == "stop" ||
         action.lookup("verb") == "restart")) {{
        return polkit.Result.YES;
    }}
}});
'''
    return system, session, rule


def _install_file(source: Path, destination: Path, privileged: bool) -> None:
    args = ['install', '-D', '-m', '0755' if destination == BINARY else '0644']
    if privileged:
        args += ['-o', 'root', '-g', 'root']
    command = (['sudo'] if privileged else []) + args + [str(source), str(destination)]
    _run_command(command, description=_file_description('create', destination, privileged))


class _SelinuxLabelError(RuntimeError):
    pass


def _apply_selinux_label(is_dry_run: bool = False) -> None:
    binary = str(BINARY)
    for command in (['sudo', 'restorecon', binary], ['matchpathcon', '-V', binary]):
        if is_dry_run:
            _print_status(_command_description(command), STATUS_SKIP)
            continue
        result = _run_command(command, check=False)
        if result.returncode == 0:
            continue
        message = f'SELinux labeling failed. {shlex.join(command)} exited with status {result.returncode}.'
        diagnostics = '\n'.join(output for output in (result.stdout.strip(), result.stderr.strip()) if output)
        raise _SelinuxLabelError(f'{message}\n{diagnostics}'.rstrip())


def _install_service_commands() -> list[list[str]]:
    return [
        ['systemd-analyze', 'verify', str(SYSTEM_UNIT)],
        ['systemd-analyze', '--user', 'verify', str(USER_UNIT)],
        ['sudo', 'systemctl', 'daemon-reload'],
        ['systemctl', '--user', 'daemon-reload'],
        ['systemctl', '--user', 'enable', USER_NAME],
        ['systemctl', '--user', 'is-enabled', USER_NAME],
        ['systemctl', '--user', 'start', USER_NAME],
        ['systemctl', '--user', 'is-active', USER_NAME],
        ['systemctl', '--system', 'is-active', SYSTEM_NAME],
    ]


def _stage_install_files(directory: Path, contents: tuple) -> dict[Path, Path]:
    sources = {BINARY: ROOT / RELEASE_BINARY}
    for destination, name, content in zip((SYSTEM_UNIT, USER_UNIT, POLKIT), ('system', 'session', 'rule'), contents):
        source = directory / name
        source.write_text(content, encoding='utf-8')
        sources[destination] = source
    return sources


def _install(is_dry_run: bool = False, *, use_root: bool = False) -> bool:
    failures = []
    has_skipped_root_checks = False
    try:
        contents = _contents()
        is_policy_available = _preflight(is_dry_run)
    except (RuntimeError, OSError, subprocess.CalledProcessError) as error:
        if not is_dry_run:
            raise
        failures.append(str(error))
        is_policy_available = _policy_available()
    is_root_available = is_dry_run and _authorize_dry_run_root(use_root, failures)

    created = []
    attempted = []
    try:
        staging = nullcontext() if is_dry_run else tempfile.TemporaryDirectory()
        with staging as temp:
            if temp is not None:
                sources = _stage_install_files(Path(temp), contents)
            for dest, privileged in _components():
                if is_dry_run:
                    has_skipped_root_checks |= _check_dry_run_path(
                        dest, privileged, is_install=True, use_root=is_root_available, failures=failures,
                    )
                else:
                    created.append((dest, privileged))
                    _install_file(sources[dest], dest, privileged)
            if is_policy_available:
                _apply_selinux_label(is_dry_run)
            for command in _install_service_commands():
                if is_dry_run:
                    _print_status(_command_description(command), STATUS_SKIP)
                else:
                    attempted.append(command)
                    _run_command(command)
    except Exception as error:
        if is_dry_run:
            raise
        if isinstance(error, _SelinuxLabelError):
            print(f'Error: {error}', file=sys.stderr)
        if ['systemctl', '--user', 'start', USER_NAME] in attempted:
            for command in (['systemctl', '--user', 'stop', USER_NAME], ['sudo', 'systemctl', 'stop', SYSTEM_NAME]):
                result = _run_command(command, check=False)
                if result.returncode:
                    print(f'Rollback stop failed: {result.stderr}', file=sys.stderr)
        if ['systemctl', '--user', 'enable', USER_NAME] in attempted:
            _run_command(['systemctl', '--user', 'disable', USER_NAME], check=False)
        for path, privileged in reversed(created):
            command = (['sudo'] if privileged else []) + ['rm', '-f', str(path)]
            result = _run_command(command, check=False, description=_file_description('remove', path, privileged))
            if result.returncode:
                print(f'Rollback failed for {path}: {result.stderr}', file=sys.stderr)
        for cmd in (['sudo', 'systemctl', 'daemon-reload'], ['systemctl', '--user', 'daemon-reload']):
            result = _run_command(cmd, check=False)
            if result.returncode:
                print(f'Rollback reload failed: {result.stderr}', file=sys.stderr)
        raise
    if is_dry_run:
        if failures:
            raise RuntimeError('\n'.join(failures))
        return has_skipped_root_checks
    print('\nErgo Switcher started and autostart enabled.')
    if is_policy_available:
        print('SELinux label applied and verified.')
    return False


def _uninstall_service_commands() -> list[tuple[list[str], str]]:
    return [
        (['systemctl', '--user', 'daemon-reload'], 'user daemon reload'),
        (['sudo', 'systemctl', 'daemon-reload'], 'system daemon reload'),
        (['systemctl', '--user', 'reset-failed', USER_NAME], 'user reset-failed'),
        (['sudo', 'systemctl', 'reset-failed', SYSTEM_NAME], 'system reset-failed'),
        (['systemctl', '--user', 'disable', '--now', USER_NAME], 'user service'),
        (['sudo', 'systemctl', 'stop', SYSTEM_NAME], 'system service'),
    ]


def _uninstall(is_dry_run: bool = False, *, use_root: bool = False) -> bool:
    failures = []
    has_skipped_root_checks = False
    is_root_available = is_dry_run and use_root and _authorize_dry_run_root(use_root, failures)
    for command, label in _uninstall_service_commands():
        if is_dry_run:
            _print_status(_command_description(command), STATUS_SKIP)
            continue
        result = _run(command, check=False)
        status = STATUS_OK
        if result.returncode:
            # Missing units are already removed; other failures must be reported.
            if any(message in result.stderr for message in ('not loaded', 'not found', 'does not exist')):
                status = STATUS_UNIT_ABSENT
            else:
                status = STATUS_FAILED
                failures.append(f'{label}: {result.stderr.strip()}')
        _print_status(_command_description(command), status)
    for path, is_privileged in _components(is_install=False):
        if is_dry_run:
            has_skipped_root_checks |= _check_dry_run_path(
                path, is_privileged, is_install=False, use_root=is_root_available, failures=failures,
            )
            continue
        description = _file_description('remove', path, is_privileged)
        try:
            is_present = _path_exists(path, is_privileged)
        except RuntimeError as error:
            _print_status(description, STATUS_FAILED)
            failures.append(str(error))
            continue
        if not is_present:
            _print_status(f'{description} (already absent)', STATUS_SKIP)
            continue
        command = (['sudo'] if is_privileged else []) + ['rm', '-f', '--', str(path)]
        result = _run_command(command, check=False, description=description)
        if result.returncode:
            failures.append(f'{path}: {result.stderr.strip()}')
    for command in (['sudo', 'systemctl', 'daemon-reload'], ['systemctl', '--user', 'daemon-reload']):
        if is_dry_run:
            _print_status(_command_description(command), STATUS_SKIP)
            continue
        result = _run_command(command, check=False)
        if result.returncode:
            failures.append('daemon reload: ' + result.stderr.strip())
    print()
    if not is_dry_run and not failures:
        print('Uninstall done.')
    print('User settings, statistics and cached icons are retained in their XDG directories')
    if failures:
        if not is_dry_run:
            _print_status('Uninstall did not finish.', STATUS_FAILED)
        raise RuntimeError('\n'.join(failures))
    return has_skipped_root_checks


def _read_protected_path_mode(path: Path) -> Optional[int]:
    command = ['sudo', '-n', '--', 'env', 'LC_ALL=C', 'stat', '--format=%f', '--', str(path)]
    result = _run(command, check=False)
    if result.returncode == 0:
        try:
            return int(result.stdout.strip(), 16)
        except ValueError:
            raise RuntimeError(f'Cannot determine the file type of {path}.') from None
    if result.stderr.rstrip().endswith(': No such file or directory'):
        return None
    raise RuntimeError(f'Cannot check {path}: {result.stderr.strip()}')


def _check_dry_run_path(
    path: Path, is_privileged: bool, *, is_install: bool, use_root: bool, failures: list[str],
) -> bool:
    """Report the path check and return whether it was skipped for lack of root access."""
    action = 'create' if is_install else 'remove'
    description = _file_description(action, path, is_privileged)
    try:
        mode = _read_protected_path_mode(path) if use_root and is_privileged else path.lstat().st_mode
    except FileNotFoundError:
        mode = None
    except PermissionError:
        _print_status(description, STATUS_SKIP_NEED_ROOT)
        return True
    except (OSError, RuntimeError) as error:
        failures.append(str(error))
        _print_status(description, STATUS_FAILED)
        return False
    if mode is None:
        if not is_install:
            description += ' (already absent)'
        _print_status(description, STATUS_CHECK_OK)
    elif is_install:
        failures.append(f'Installation path already exists: {path}')
        _print_status(description, STATUS_FAILED)
    elif stat.S_ISDIR(mode):
        failures.append(f'Cannot remove installation path because it is a directory: {path}')
        _print_status(description, STATUS_FAILED)
    else:
        _print_status(description, STATUS_CHECK_OK)
    return False


def _main() -> None:
    _check_invocation()
    action, *options = sys.argv[1:] or ['']
    if action not in ('install', 'uninstall') or options not in (
        [], ['--dry-run'], ['--dry-run', '--root'], ['--root', '--dry-run'],
    ):
        raise RuntimeError('Usage: installer.sh {install|uninstall} [--dry-run [--root]]')
    operation = _install if action == 'install' else _uninstall
    if options:
        print(f'Dry run: {action}')
        try:
            has_skipped_root_checks = operation(is_dry_run=True, use_root='--root' in options)
        except (RuntimeError, OSError, subprocess.CalledProcessError):
            print('\n=== Dry run result ===', flush=True)
            raise
        print('\n=== Dry run result ===')
        summary = 'No blockers found in completed checks.'
        if has_skipped_root_checks:
            summary += f' To check [{_color_status(STATUS_SKIP_NEED_ROOT)}], add --root to dry run'
        print(summary)
    else:
        operation()


if __name__ == '__main__':
    try:
        _main()
    except _SelinuxLabelError:
        sys.exit(1)
    except (RuntimeError, OSError, subprocess.CalledProcessError) as error:
        print(f'Error: {error}', file=sys.stderr)
        sys.exit(1)
