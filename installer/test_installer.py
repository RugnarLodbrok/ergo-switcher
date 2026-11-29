import os
import subprocess
import tempfile
import unittest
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
                    patch.object(installer, '_path_exists', side_effect=lambda path, _privileged: path in installer.LEGACY_ICONS), \
                    patch.object(installer, '_policy_available', return_value=False), \
                    patch.object(installer, '_install_file') as install_file, \
                    patch.object(installer, '_run'), \
                    patch.object(installer, '_systemctl', side_effect=systemctl), \
                    patch('builtins.print'):
                installer._install()
        self.assertEqual(
            [entry.args[1] for entry in install_file.call_args_list],
            [installer.BINARY, installer.SYSTEM_UNIT, installer.USER_UNIT, installer.POLKIT],
        )

    def test_starts_session_after_enabling_autostart_on_a_clean_profile(self) -> None:
        with tempfile.TemporaryDirectory() as home, \
                patch.dict(os.environ, {'HOME': home}), \
                patch.object(installer, '_preflight', return_value=False), \
                patch.object(installer, '_install_file'), \
                patch.object(installer, '_run'), \
                patch.object(installer, '_systemctl') as systemctl, \
                patch.object(installer, '_instructions'), \
                patch('builtins.print'):
            installer._install()
            self.assertFalse((Path(home) / '.config/ergo-switcher').exists())
        self.assertEqual(systemctl.call_args_list[-5:], [
            call('enable', installer.USER_NAME, user=True),
            call('is-enabled', installer.USER_NAME, user=True),
            call('start', installer.USER_NAME, user=True),
            call('is-active', installer.USER_NAME, user=True),
            call('is-active', installer.SYSTEM_NAME),
        ])

    def test_failed_start_stops_services_and_rolls_back(self) -> None:
        completed = subprocess.CompletedProcess([], 0, '', '')

        def systemctl(*args: str, **kwargs: object) -> subprocess.CompletedProcess:
            if args == ('start', installer.USER_NAME):
                raise subprocess.CalledProcessError(1, args)
            return completed

        with patch.object(installer, '_preflight', return_value=False), \
                patch.object(installer, '_install_file'), \
                patch.object(installer, '_run', return_value=completed) as run, \
                patch.object(installer, '_systemctl', side_effect=systemctl) as control, \
                patch('builtins.print'):
            with self.assertRaises(subprocess.CalledProcessError):
                installer._install()
        run.assert_any_call(['systemctl', '--user', 'stop', installer.USER_NAME], check=False)
        run.assert_any_call(['sudo', 'systemctl', 'stop', installer.SYSTEM_NAME], check=False)
        control.assert_any_call('disable', installer.USER_NAME, user=True, check=False)
        run.assert_any_call(['sudo', 'rm', '-f', str(installer.BINARY)], check=False)

    def test_removes_legacy_icons_and_preserves_xdg_user_files(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            config = root / 'config'
            cache = root / 'cache'
            state = root / 'state'
            legacy_icons = tuple(root / icon.name for icon in installer.LEGACY_ICONS)
            user_files = (
                config / 'ergo-switcher/config.toml',
                cache / 'ergo-switcher/icons/e_light.svg',
                state / 'ergo-switcher/statistics.sqlite3',
            )
            for path in (*legacy_icons, *user_files):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text('keep user files', encoding='utf-8')

            def run(args: list[str], check: bool = True) -> subprocess.CompletedProcess:
                if 'rm' in args:
                    Path(args[-1]).unlink()
                return subprocess.CompletedProcess(args, 0, '', '')

            with patch.dict(os.environ, {
                    'XDG_CONFIG_HOME': str(config), 'XDG_CACHE_HOME': str(cache), 'XDG_STATE_HOME': str(state),
            }), patch.object(installer, 'LEGACY_ICONS', legacy_icons), \
                    patch.object(installer, '_path_exists', side_effect=lambda path, _privileged: path.is_relative_to(root) and path.exists()), \
                    patch.object(installer, '_run', side_effect=run), \
                    patch('builtins.print'):
                installer._uninstall()
            self.assertTrue(all(not path.exists() for path in legacy_icons))
            self.assertTrue(all(path.read_text(encoding='utf-8') == 'keep user files' for path in user_files))

    def test_rollback_leaves_legacy_icons_alone(self) -> None:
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


if __name__ == '__main__':
    unittest.main()
