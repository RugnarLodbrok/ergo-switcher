from __future__ import annotations

import argparse
import fcntl
import os
import signal
import sys
from contextlib import contextmanager, nullcontext
from pathlib import Path
from types import FrameType
from typing import Iterator

from ..framework.model import SubprocessExecutor
from ..framework.runner import ConsoleReport, Mode, Runner
from .environment import DEFAULT_EXECUTABLE, InstallerContext, current_user, paths_from_environment, require_executable
from .plans import install_plan, uninstall_plan

_INSTALL = 'install'
_UNINSTALL = 'uninstall'
_LOCK_DIRECTORY = Path('/etc/systemd')
_INTERRUPTED_MESSAGE = b'\nInterrupted\n'


@contextmanager
def _lock() -> Iterator[None]:
    lock_fd = os.open(_LOCK_DIRECTORY, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield
    finally:
        os.close(lock_fd)


class _Interrupt:
    def __init__(self) -> None:
        self.is_requested = False

    @contextmanager
    def watch(self) -> Iterator[None]:
        previous = signal.signal(signal.SIGINT, self._record)
        try:
            yield
        finally:
            signal.signal(signal.SIGINT, previous)

    def _record(self, signum: int, frame: FrameType | None) -> None:
        self.is_requested = True
        try:
            os.write(sys.stderr.fileno(), _INTERRUPTED_MESSAGE)
        except OSError:
            pass


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description='Ergo Switcher installer prototype')
    actions = parser.add_subparsers(dest='operation', required=True)
    for operation in (_INSTALL, _UNINSTALL):
        action = actions.add_parser(operation)
        action.add_argument('--dry-run', action='store_true', help='Run read-only checks')
        action.add_argument('--root', action='store_true', help='Allow sudo for dry-run checks')
        action.add_argument('-v', '--verbose', action='store_true', help='Show commands and text file contents')
        action.add_argument('--binary', type=Path, default=DEFAULT_EXECUTABLE, help='Path to the Ergo Switcher executable')
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _parser()
    options = parser.parse_args(argv)
    if options.root and not options.dry_run:
        parser.error('--root requires --dry-run')
    mode = Mode.DRY_RUN if options.dry_run else Mode.APPLY
    interrupt = _Interrupt()
    with nullcontext() if options.dry_run else interrupt.watch():
        return _run(options, mode, interrupt)


def _run(options: argparse.Namespace, mode: Mode, interrupt: _Interrupt) -> int:
    try:
        paths = paths_from_environment()
        source = options.binary.absolute()
        ctx = InstallerContext(SubprocessExecutor(), is_root_requested=options.root, executable=source, user=current_user())
        with nullcontext() if mode is Mode.DRY_RUN else _lock():
            if options.operation == _INSTALL:
                require_executable(source)
                plan = install_plan(paths)
            else:
                plan = uninstall_plan(paths, source)
            report = ConsoleReport(mode, sys.stdout, sys.stderr)
            runner = Runner(is_verbose=options.verbose)
            success = runner.run(plan, ctx, mode, report, is_interrupted=lambda: interrupt.is_requested)
    except (OSError, ValueError, KeyError) as error:
        print(f'Cannot start installer: {error}', file=sys.stderr)
        return 1
    return 0 if success else 1


if __name__ == '__main__':
    raise SystemExit(main())
