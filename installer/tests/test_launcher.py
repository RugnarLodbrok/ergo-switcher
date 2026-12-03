import os
import subprocess
import tempfile
import unittest
from pathlib import Path


_LAUNCHER = Path(__file__).resolve().parents[1] / 'installer.sh'


class LauncherTests(unittest.TestCase):
    def test_selects_python_311_after_unsupported_python3(self) -> None:
        with tempfile.TemporaryDirectory(prefix='installer launcher ', dir='/tmp') as directory:
            path = Path(directory)
            (path / 'dirname').symlink_to('/usr/bin/dirname')
            self._interpreter(path / 'python3', 1)
            self._interpreter(path / 'python3.11', 0)
            result = self._run(path)
            self.assertEqual(result.returncode, 0)
            self.assertIn('selected python3.11', result.stdout)

    def test_rejects_unsupported_python(self) -> None:
        with tempfile.TemporaryDirectory(prefix='installer launcher ', dir='/tmp') as directory:
            path = Path(directory)
            self._interpreter(path / 'python3', 1)
            self._interpreter(path / 'python3.10', 0)
            result = self._run(path)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('Python 3.11 or newer is required.', result.stderr)

    @staticmethod
    def _interpreter(path: Path, version_result: int) -> None:
        path.write_text(
            f'#!/bin/sh\nif [ "$1" = -c ]; then exit {version_result}; fi\n'
            f'printf "selected {path.name}\\n"\n',
            encoding='utf-8',
        )
        path.chmod(0o755)

    @staticmethod
    def _run(path: Path) -> subprocess.CompletedProcess[str]:
        environment = os.environ.copy()
        environment['PATH'] = str(path)
        return subprocess.run(['/bin/bash', str(_LAUNCHER), '--help'], cwd='/tmp', env=environment,
                              text=True, capture_output=True, check=False)


if __name__ == '__main__':
    unittest.main()
