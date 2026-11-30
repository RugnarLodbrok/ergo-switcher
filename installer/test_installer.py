import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack, redirect_stdout
from io import StringIO
from pathlib import Path
from unittest.mock import call, patch

import installer


class QdbusTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def _executable(self, directory: Path, name: str) -> Path:
        executable = directory / name
        executable.write_text('#!/bin/sh\nexit 0\n', encoding='utf-8')
        executable.chmod(0o755)
        return executable

    def _find(self, path: str) -> str:
        with patch.object(installer, 'SYSTEM_PATH', path):
            return installer._find_qdbus()

    def test_accepts_each_supported_name(self) -> None:
        for name in installer.QDBUS_NAMES:
            with self.subTest(name=name):
                executable = self._executable(self.root, name)
                self.assertEqual(self._find(str(self.root)), str(executable))
                executable.unlink()

    def test_prefers_qt6_names_across_path_directories(self) -> None:
        first = self.root / 'first'
        second = self.root / 'second'
        first.mkdir()
        second.mkdir()
        self._executable(first, 'qdbus')
        qt6 = self._executable(second, 'qdbus6')
        path = os.pathsep.join((str(first), str(second)))
        self.assertEqual(self._find(path), str(qt6))
        preferred = self._executable(second, 'qdbus-qt6')
        self.assertEqual(self._find(path), str(preferred))

    def test_skips_non_executable_files_and_directories(self) -> None:
        (self.root / 'qdbus-qt6').write_text('not executable', encoding='utf-8')
        (self.root / 'qdbus6').mkdir()
        executable = self._executable(self.root, 'qdbus')
        self.assertEqual(self._find(str(self.root)), str(executable))

    def test_reports_missing_commands_and_system_path(self) -> None:
        with self.assertRaises(RuntimeError) as raised:
            self._find(str(self.root))
        message = str(raised.exception)
        for name in installer.QDBUS_NAMES:
            self.assertIn(name, message)
        self.assertIn(str(self.root), message)

    def test_rejects_command_available_only_in_user_path(self) -> None:
        user_directory = self.root / 'user'
        service_directory = self.root / 'service'
        user_directory.mkdir()
        service_directory.mkdir()
        self._executable(user_directory, 'qdbus-qt6')
        with patch.dict(os.environ, {'PATH': str(user_directory)}):
            with self.assertRaises(RuntimeError):
                self._find(str(service_directory))


class TrayInstallationTests(unittest.TestCase):
    def test_only_explicit_restart_exit_status_forces_restart(self) -> None:
        system, *_ = installer._contents()
        self.assertIn('\nSuccessExitStatus=75\n', system)
        self.assertIn('\nRestartForceExitStatus=75\n', system)
        self.assertNotIn('\nRestart=always\n', system)
        self.assertNotIn('\nRestart=on-success\n', system)

    def test_session_unit_starts_the_installed_binary_via_the_system_unit(self) -> None:
        system, session, _ = installer._contents()
        self.assertIn(f'\nExecStart=systemctl --system start {installer.SYSTEM_NAME}\n', session)
        self.assertIn(f'\nExecStart={installer.BINARY} --xdg-from-user-systemd\n', system)

    def test_installs_service_files_without_standalone_svg(self) -> None:
        def systemctl(*args: str, user: bool = False, check: bool = True) -> subprocess.CompletedProcess:
            return subprocess.CompletedProcess(args, 0 if check else 1, '', '')

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            release = root / 'target/release/ergo-switcher'
            release.parent.mkdir(parents=True)
            release.touch(mode=0o755)
            with patch.object(installer, 'ROOT', root), \
                    patch.dict(os.environ, {'XDG_SESSION_TYPE': 'wayland', 'XDG_CURRENT_DESKTOP': 'KDE'}), \
                    patch.object(installer, '_find_qdbus', return_value='qdbus'), \
                    patch.object(installer, '_path_exists', return_value=False), \
                    patch.object(installer, '_policy_available', return_value=False), \
                    patch.object(installer, '_install_file') as install_file, \
                    patch.object(installer, '_run') as run, \
                    patch.object(installer.subprocess, 'run'), \
                    patch.object(installer, '_systemctl', side_effect=systemctl), \
                    patch('builtins.print') as output:
                installer._install()
        self.assertEqual(
            [entry.args[1] for entry in install_file.call_args_list],
            [installer.BINARY, installer.SYSTEM_UNIT, installer.USER_UNIT, installer.POLKIT],
        )
        commands = [entry.args[0] for entry in run.call_args_list]
        for command in (['sudo', 'restorecon', str(installer.BINARY)], ['matchpathcon', '-V', str(installer.BINARY)]):
            self.assertNotIn(command, commands)
        output.assert_called_with('\nErgo Switcher started and autostart enabled.')

    def test_starts_session_after_enabling_autostart_on_a_clean_profile(self) -> None:
        with tempfile.TemporaryDirectory() as home, \
                patch.dict(os.environ, {'HOME': home}), \
                patch.object(installer, '_preflight', return_value=False), \
                patch.object(installer, '_install_file'), \
                patch.object(installer, '_run') as run, \
                patch('builtins.print'):
            installer._install()
            self.assertFalse((Path(home) / '.config/ergo-switcher').exists())
        self.assertEqual([entry.args[0] for entry in run.call_args_list[-5:]], [
            ['systemctl', '--user', 'enable', installer.USER_NAME],
            ['systemctl', '--user', 'is-enabled', installer.USER_NAME],
            ['systemctl', '--user', 'start', installer.USER_NAME],
            ['systemctl', '--user', 'is-active', installer.USER_NAME],
            ['systemctl', '--system', 'is-active', installer.SYSTEM_NAME],
        ])

    def test_failed_start_stops_services_and_rolls_back(self) -> None:
        completed = subprocess.CompletedProcess([], 0, '', '')

        def run_command(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
            if args == ['systemctl', '--user', 'start', installer.USER_NAME]:
                raise subprocess.CalledProcessError(1, args)
            return completed

        with patch.object(installer, '_preflight', return_value=False), \
                patch.object(installer, '_install_file'), \
                patch.object(installer, '_run', side_effect=run_command) as run, \
                patch('builtins.print'):
            with self.assertRaises(subprocess.CalledProcessError):
                installer._install()
        run.assert_any_call(['systemctl', '--user', 'stop', installer.USER_NAME], check=False)
        run.assert_any_call(['sudo', 'systemctl', 'stop', installer.SYSTEM_NAME], check=False)
        run.assert_any_call(['systemctl', '--user', 'disable', installer.USER_NAME], check=False)
        run.assert_any_call(['sudo', 'rm', '-f', str(installer.BINARY)], check=False)

    def test_uninstall_checks_only_installed_components_and_preserves_xdg_user_files(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / 'config'
            cache = root / 'cache'
            state = root / 'state'
            user_files = (
                config / 'ergo-switcher/config.toml',
                cache / 'ergo-switcher/icons/e_light.svg',
                state / 'ergo-switcher/statistics.sqlite3',
            )
            for path in user_files:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('keep user files', encoding='utf-8')

            def run(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
                if 'rm' in args:
                    Path(args[-1]).unlink()
                return subprocess.CompletedProcess(args, 0, '', '')

            with patch.dict(os.environ, {
                    'XDG_CONFIG_HOME': str(config), 'XDG_CACHE_HOME': str(cache), 'XDG_STATE_HOME': str(state),
            }), patch.object(installer, '_path_exists',
                             side_effect=lambda path, _privileged: path.is_relative_to(root) and path.exists()) as path_exists, \
                    patch.object(installer, '_run', side_effect=run), \
                    redirect_stdout(StringIO()) as output:
                installer._uninstall()
            self.assertTrue(all(path.read_text(encoding='utf-8') == 'keep user files' for path in user_files))
            self.assertTrue(output.getvalue().endswith(
                '\n\nUninstall done.\nUser settings, statistics and cached icons are retained in their XDG directories\n'
            ))
        self.assertCountEqual(path_exists.call_args_list, [
            call(installer.USER_UNIT, False),
            call(installer.SYSTEM_UNIT, True),
            call(installer.POLKIT, True),
            call(installer.BINARY, True),
        ])

    def test_rollback_removes_files_after_partial_installation(self) -> None:
        def install_file(source: Path, destination: Path, privileged: bool) -> None:
            if destination == installer.SYSTEM_UNIT:
                raise OSError('Synthetic installation failure')

        completed = subprocess.CompletedProcess([], 0, '', '')
        with patch.object(installer, '_preflight', return_value=False), \
                patch.object(installer, '_install_file', side_effect=install_file), \
                patch.object(installer, '_run', return_value=completed) as run, \
                patch('builtins.print'):
            with self.assertRaises(OSError):
                installer._install()
        removed = [entry.args[0][-1] for entry in run.call_args_list if 'rm' in entry.args[0]]
        self.assertEqual(removed, [str(installer.SYSTEM_UNIT), str(installer.BINARY)])


class DryRunTests(unittest.TestCase):
    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.release = self.root / installer.RELEASE_BINARY
        self.release.parent.mkdir(parents=True)
        self.release.touch(mode=0o755)
        stack.enter_context(patch.object(installer, 'ROOT', self.root))
        for name in ('BINARY', 'SYSTEM_UNIT', 'USER_UNIT', 'POLKIT'):
            stack.enter_context(patch.object(installer, name, self.root / getattr(installer, name).name))
        stack.enter_context(patch.dict(os.environ, {'XDG_SESSION_TYPE': 'wayland', 'XDG_CURRENT_DESKTOP': 'KDE'}))
        stack.enter_context(patch.object(installer, '_check_invocation'))
        stack.enter_context(patch.object(installer.shutil, 'which', return_value='/usr/bin/helper'))
        self.output = stack.enter_context(redirect_stdout(StringIO()))
        stack.enter_context(patch.object(installer.subprocess, 'run', side_effect=self._run_read_only))
        self.temporary_directory = tempfile.TemporaryDirectory
        stack.enter_context(patch.object(installer.tempfile, 'TemporaryDirectory', side_effect=AssertionError('write')))

    def _run_read_only(self, args: list[str], **kwargs: object) -> subprocess.CompletedProcess:
        if args[0] == 'systemctl':
            self.assertIn(args[2], ('show-environment', 'is-active', 'is-enabled', 'is-failed'))
            return subprocess.CompletedProcess(args, 0 if kwargs['check'] else 1, '', '')
        self.assertEqual(args, ['matchpathcon', str(installer.BINARY)])
        return subprocess.CompletedProcess(args, 0, '', '')

    def _dry_run(self, command: str, *options: str) -> None:
        with patch.object(sys, 'argv', ['installer.py', command, '--dry-run', *options]):
            installer._main()

    def test_root_dry_run_authenticates_and_only_runs_read_only_probes(self) -> None:
        for operation, action in (('install', 'create'), ('uninstall', 'remove')):
            with self.subTest(operation=operation):
                protected_paths = []
                authenticated = False

                def run(args: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                    nonlocal authenticated
                    if args == ['sudo', '-v']:
                        self.assertFalse(authenticated)
                        self.assertEqual(kwargs, {'check': True})
                        authenticated = True
                        return subprocess.CompletedProcess(args, 0, '', '')
                    if args[0] != 'sudo':
                        return self._run_read_only(args, **kwargs)
                    self.assertTrue(authenticated)
                    self.assertEqual(args[:-1], ['sudo', '-n', '--', 'env', 'LC_ALL=C', 'stat', '--format=%f', '--'])
                    path = Path(args[-1])
                    protected_paths.append(path)
                    if operation == 'uninstall' and path == installer.POLKIT:
                        return subprocess.CompletedProcess(args, 0, '81a4\n', '')
                    return subprocess.CompletedProcess(args, 1, '', f'stat: {path}: No such file or directory\n')

                with redirect_stdout(StringIO()) as output, patch.object(installer.subprocess, 'run', side_effect=run):
                    self._dry_run(operation, '--root')
                self.assertCountEqual(protected_paths, [installer.BINARY, installer.SYSTEM_UNIT, installer.POLKIT])
                self.assertIn('[cmd]: sudo -v ... [ OK ]', output.getvalue())
                self.assertIn(f'[{action} as root]: {installer.POLKIT} ... [CHECK OK]', output.getvalue())

    def test_root_dry_run_fails_on_authentication_error_without_running_protected_probes(self) -> None:
        def run(args: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            if args == ['sudo', '-v']:
                raise subprocess.CalledProcessError(1, args)
            return self._run_read_only(args, **kwargs)

        with patch.object(installer.subprocess, 'run', side_effect=run):
            with self.assertRaisesRegex(RuntimeError, 'sudo.*returned non-zero exit status'):
                self._dry_run('install', '--root')
        self.assertIn('[cmd]: sudo -v ... [FAILED]', self.output.getvalue())

    def test_root_option_requires_dry_run(self) -> None:
        with patch.object(sys, 'argv', ['installer.py', 'uninstall', '--root']):
            with self.assertRaisesRegex(RuntimeError, 'Usage:'):
                installer._main()

    def test_dry_run_lists_the_same_steps_in_the_same_order(self) -> None:
        def steps(output: str) -> list[str]:
            return [line.rsplit(' ... [', 1)[0] for line in output.splitlines()
                    if line.startswith(('[cmd]:', '[create as ', '[remove as '))]

        def run(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
            is_unit_preflight = args[0] == 'systemctl' and args[2].startswith('is-') and not check
            return subprocess.CompletedProcess(args, int(is_unit_preflight), '', '')

        for action, operation in (('install', installer._install), ('uninstall', installer._uninstall)):
            with self.subTest(action=action):
                if action == 'uninstall':
                    for path, _ in installer._components():
                        path.touch()
                self.output.seek(0)
                self.output.truncate()
                self._dry_run(action)
                expected = steps(self.output.getvalue())
                with redirect_stdout(StringIO()) as real_output, \
                        patch.object(installer.tempfile, 'TemporaryDirectory', self.temporary_directory), \
                        patch.object(installer, '_run', side_effect=run), \
                        patch.object(installer.subprocess, 'run'), \
                        patch.object(installer, '_path_exists', side_effect=lambda path, _: path.exists()):
                    operation()
                self.assertEqual(steps(real_output.getvalue()), expected)

    def test_install_reports_plan_and_checks_without_changes(self) -> None:
        before = sorted(self.root.rglob('*'))
        self._dry_run('install')
        self.assertEqual(sorted(self.root.rglob('*')), before)
        output = self.output.getvalue()
        file_lines = []
        for path, is_privileged in installer._components():
            owner = 'root' if is_privileged else 'user'
            file_lines.append(f'[create as {owner}]: {path} ... [CHECK OK]')
        self.assertEqual([line for line in output.splitlines() if line.startswith('[create as ')], file_lines)
        self.assertIn('[cmd]: sudo -v ... [SKIP]', output.splitlines())
        self.assertIn('[cmd]: systemctl --user show-environment ... [ OK ]', output.splitlines())
        self.assertIn(f'[cmd]: sudo restorecon {installer.BINARY} ... [SKIP]', output.splitlines())
        self.assertIn(f'[cmd]: matchpathcon -V {installer.BINARY} ... [SKIP]', output.splitlines())
        self.assertIn(f'[cmd]: systemd-analyze verify {installer.SYSTEM_UNIT} ... [SKIP]', output.splitlines())
        self.assertIn(f'[cmd]: systemctl --user is-active {installer.USER_NAME} ... [SKIP]', output.splitlines())
        self.assertTrue(output.endswith('\n\n=== Dry run result ===\n'
                                        'No blockers found in completed checks.\n'))

    def test_uninstall_reports_plan_and_leaves_existing_files_in_place(self) -> None:
        self.release.unlink()
        installer.BINARY.write_text('installed', encoding='utf-8')
        self._dry_run('uninstall')
        self.assertEqual(installer.BINARY.read_text(encoding='utf-8'), 'installed')
        output = self.output.getvalue()
        self.assertIn(f'[cmd]: systemctl --user disable --now {installer.USER_NAME} ... [SKIP]', output)
        self.assertIn(f'[remove as root]: {installer.BINARY} ... [CHECK OK]', output)
        self.assertIn(f'[remove as user]: {installer.USER_UNIT} (already absent) ... [CHECK OK]', output)
        self.assertIn('\n\nUser settings, statistics and cached icons are retained in their XDG directories\n', output)
        self.assertEqual([line for line in output.splitlines() if line.startswith('[cmd]:')][-2:], [
            '[cmd]: sudo systemctl daemon-reload ... [SKIP]',
            '[cmd]: systemctl --user daemon-reload ... [SKIP]',
        ])

    def test_install_reports_missing_release_binary(self) -> None:
        self.release.unlink()
        with self.assertRaisesRegex(RuntimeError, 'Build the executable'):
            self._dry_run('install')
        self.assertTrue(self.output.getvalue().endswith('\n\n=== Dry run result ===\n'))

    def test_install_rejects_dangling_symlink_at_target_path(self) -> None:
        installer.BINARY.symlink_to(self.root / 'missing')
        with self.assertRaisesRegex(RuntimeError, 'Installation path already exists'):
            self._dry_run('install')
        self.assertIn(f'[create as root]: {installer.BINARY} ... [FAILED]', self.output.getvalue())
        self.assertIn(f'[create as user]: {installer.USER_UNIT} ... [CHECK OK]', self.output.getvalue())

    def test_uninstall_rejects_directory_at_target_path(self) -> None:
        installer.POLKIT.mkdir()
        with self.assertRaisesRegex(RuntimeError, 'because it is a directory'):
            self._dry_run('uninstall')

    def test_inaccessible_path_is_reported_as_unchecked(self) -> None:
        original_lstat = Path.lstat

        def lstat(path: Path) -> os.stat_result:
            if path == installer.POLKIT:
                raise PermissionError
            return original_lstat(path)

        with patch.object(Path, 'lstat', lstat):
            self._dry_run('install')
            self._dry_run('uninstall')
        for action in ('create', 'remove'):
            self.assertIn(f'[{action} as root]: {installer.POLKIT} ... [SKIP, NEED ROOT]', self.output.getvalue())
        self.assertEqual(self.output.getvalue().splitlines().count(
            'No blockers found in completed checks. To check [SKIP, NEED ROOT], add --root to dry run'
        ), 2)
        with patch.object(Path, 'lstat', lstat), patch.object(self.output, 'isatty', return_value=True), \
                patch.dict(os.environ, {'TERM': 'xterm', 'NO_COLOR': ''}):
            self._dry_run('uninstall')
        self.assertEqual(self.output.getvalue().splitlines()[-1],
                         'No blockers found in completed checks. To check '
                         '[\033[33mSKIP, NEED ROOT\033[0m], add --root to dry run')


class StatusOutputTests(unittest.TestCase):
    def test_colors_only_status_text_on_a_terminal(self) -> None:
        output = StringIO()
        with redirect_stdout(output), patch.object(output, 'isatty', return_value=True), \
                patch.object(installer.shutil, 'get_terminal_size', return_value=os.terminal_size((32, 24))), \
                patch.dict(os.environ, {'TERM': 'xterm', 'NO_COLOR': ''}):
            for status in (installer.STATUS_OK, installer.STATUS_FAILED, installer.STATUS_SKIP,
                           installer.STATUS_SKIP_NEED_ROOT):
                installer._print_status('Step', status)
        self.assertEqual(output.getvalue().splitlines(), [
            'Step' + ' ' * 18 + '... [ \033[32mOK\033[0m ]',
            'Step' + ' ' * 16 + '... [\033[31mFAILED\033[0m]',
            'Step' + ' ' * 18 + '... [\033[32mSKIP\033[0m]',
            'Step' + ' ' * 7 + '... [\033[33mSKIP, NEED ROOT\033[0m]',
        ])

    def test_terminal_alignment_handles_wide_text_and_long_lines(self) -> None:
        output = StringIO()
        long_description = '[create as root]: /a/long/installation/path'
        with redirect_stdout(output), patch.object(output, 'isatty', return_value=True), \
                patch.object(installer.shutil, 'get_terminal_size', return_value=os.terminal_size((24, 24))), \
                patch.dict(os.environ, {'NO_COLOR': '1'}):
            installer._print_status('路径', installer.STATUS_CHECK_OK)
            installer._print_status(long_description, installer.STATUS_CHECK_OK)
        self.assertEqual(output.getvalue().splitlines(), [
            '路径' + ' ' * 6 + '... [CHECK OK]',
            long_description,
            ' ' * 10 + '... [CHECK OK]',
        ])

    def test_file_creation_identifies_root_and_user(self) -> None:
        output = StringIO()
        completed = subprocess.CompletedProcess([], 0, '', '')
        with redirect_stdout(output), patch.object(installer, '_run', return_value=completed):
            installer._install_file(Path('source'), installer.BINARY, True)
            installer._install_file(Path('source'), installer.USER_UNIT, False)
        self.assertEqual(output.getvalue().splitlines(), [
            f'[create as root]: {installer.BINARY} ... [ OK ]',
            f'[create as user]: {installer.USER_UNIT} ... [ OK ]',
        ])


class SudoPreflightTests(unittest.TestCase):
    def setUp(self) -> None:
        stack = ExitStack()
        self.addCleanup(stack.close)
        root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        release = root / installer.RELEASE_BINARY
        release.parent.mkdir(parents=True)
        release.touch(mode=0o755)
        stack.enter_context(patch.object(installer, 'ROOT', root))
        stack.enter_context(patch.dict(os.environ, {'XDG_SESSION_TYPE': 'wayland', 'XDG_CURRENT_DESKTOP': 'KDE'}))
        stack.enter_context(patch.object(installer, '_find_qdbus', return_value='qdbus'))
        stack.enter_context(patch.object(installer, '_policy_available', return_value=False))
        stack.enter_context(patch('builtins.print'))

    def test_authenticates_with_terminal_before_protected_checks(self) -> None:
        commands = []

        def run(args: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            commands.append(args)
            if args == ['sudo', '-v']:
                self.assertEqual(kwargs, {'check': True})
                return subprocess.CompletedProcess(args, 0, '', '')
            status = 0 if kwargs['check'] else (3 if args[0] == 'sudo' else 1)
            return subprocess.CompletedProcess(args, status, '', '')

        with patch.object(installer.os.path, 'lexists') as user_path, \
                patch.object(installer.subprocess, 'run', side_effect=run):
            def check_user_path(path: Path) -> bool:
                self.assertEqual(path, installer.USER_UNIT)
                self.assertNotIn(['sudo', '-v'], commands)
                return False

            user_path.side_effect = check_user_path
            installer._preflight()

        user_path.assert_called_once()
        auth_index = commands.index(['sudo', '-v'])
        self.assertIn(['systemctl', '--user', 'is-failed', installer.USER_NAME], commands[:auth_index])
        self.assertCountEqual(
            [command[-1] for command in commands[auth_index + 1:]],
            [str(path) for path in (installer.BINARY, installer.SYSTEM_UNIT, installer.POLKIT)],
        )

    def test_failed_or_cancelled_authentication_stops_before_writes(self) -> None:
        for error, expected in (
            (subprocess.CalledProcessError(1, ['sudo', '-v']), subprocess.CalledProcessError),
            (KeyboardInterrupt(), RuntimeError),
        ):
            with self.subTest(error=type(error)), \
                    patch.object(installer, '_path_exists', return_value=False) as path_exists, \
                    patch.object(installer, '_systemctl') as systemctl, \
                    patch.object(installer.subprocess, 'run', side_effect=error) as run, \
                    patch.object(installer.tempfile, 'TemporaryDirectory') as temporary_directory:
                systemctl.return_value = subprocess.CompletedProcess([], 1, '', '')
                with self.assertRaises(expected):
                    installer._install()
                run.assert_called_once_with(['sudo', '-v'], check=True)
                path_exists.assert_called_once_with(installer.USER_UNIT, False)
                temporary_directory.assert_not_called()


class SelinuxInstallationTests(unittest.TestCase):
    restore_label = ['sudo', 'restorecon', str(installer.BINARY)]
    verify_label = ['matchpathcon', '-V', str(installer.BINARY)]

    def test_reports_verified_label_even_with_former_skip_variable_set(self) -> None:
        completed = subprocess.CompletedProcess([], 0, '', '')
        with patch.dict(os.environ, {'ERGO_SWITCHER_INSTALL_SELINUX_SKIP': '1'}), \
                patch.object(installer, '_preflight', return_value=True), \
                patch.object(installer, '_install_file'), \
                patch.object(installer, '_run', return_value=completed) as run, \
                patch.object(installer, '_systemctl'), \
                patch('builtins.print') as output:
            installer._install()

        self.assertEqual([entry.args[0] for entry in run.call_args_list[:2]], [self.restore_label, self.verify_label])
        self.assertEqual(output.call_args_list[-2:], [
            call('\nErgo Switcher started and autostart enabled.'),
            call('SELinux label applied and verified.'),
        ])

    def test_reports_each_selinux_command_failure_before_rolling_back(self) -> None:
        for failing_command, stdout, stderr in (
            (self.restore_label, '', 'permission denied'),
            (self.verify_label, 'label mismatch', ''),
        ):
            with self.subTest(command=failing_command), \
                    patch.object(installer, '_preflight', return_value=True), \
                    patch.object(installer, '_install_file'), \
                    patch.object(installer, '_systemctl') as systemctl, \
                    patch('builtins.print') as output, \
                    patch.object(installer, '_run') as run:
                def run_command(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
                    if args == failing_command:
                        return subprocess.CompletedProcess(args, 1, stdout, stderr)
                    if 'rm' in args:
                        output.assert_any_call(
                            f'Error: SELinux labeling failed. {shlex.join(failing_command)} exited with status 1.\n'
                            f'{stdout or stderr}',
                            file=sys.stderr,
                        )
                    return subprocess.CompletedProcess(args, 0, '', '')

                run.side_effect = run_command
                with self.assertRaises(RuntimeError):
                    installer._install()

                systemctl.assert_not_called()
                commands = [entry.args[0] for entry in run.call_args_list]
                self.assertEqual(self.verify_label in commands, failing_command == self.verify_label)
                self.assertEqual(
                    [command[-1] for command in commands if 'rm' in command],
                    [str(path) for path in (installer.POLKIT, installer.USER_UNIT, installer.SYSTEM_UNIT, installer.BINARY)],
                )


if __name__ == '__main__':
    unittest.main()
