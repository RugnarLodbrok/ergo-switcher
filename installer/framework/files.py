from __future__ import annotations

import errno
import os
import tempfile
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path
from stat import S_ISDIR, S_ISVTX

from .actions import Action, Command, FileContent, Run, apply_undo_actions, command_failure
from .model import Context, Outcome, Privilege, Status

_PATH_ABSENT = 3
_EXISTS = 'if [ -e "$1" ] || [ -L "$1" ]; then exit 0; else exit 3; fi'
_ACCESS_PARENT = 'test -d "$1" && test -w "$1" && test -x "$1"'
_REMOVABLE = 'test ! -d "$1" || test -L "$1"'
_REMOVE_DIRECTORY = 'if [ -d "$1" ] && [ ! -L "$1" ]; then rmdir --ignore-fail-on-non-empty -- "$1"; fi'


@dataclass(frozen=True)
class Text:
    value: str | Callable[[Context], str]

    def resolve(self, ctx: Context) -> str:
        return self.value(ctx) if callable(self.value) else self.value


@dataclass(frozen=True)
class RunningExecutable:
    pass


@dataclass(frozen=True)
class Create:
    path: Path
    source: Text | RunningExecutable
    chmod: int


@dataclass(frozen=True)
class Remove:
    path: Path


def path_exists(ctx: Context, path: Path, *, as_root: bool) -> bool:
    if not as_root:
        try:
            path.lstat()
        except FileNotFoundError:
            return False
        return True
    output = ctx.executor.run(['sh', '-c', _EXISTS, 'sh', str(path)], as_root=True)
    if output.return_code == 0:
        return True
    if output.return_code == _PATH_ABSENT and not output.stderr:
        ctx.set_command_status(output, Status.MISSING_OK)
        return False
    raise OSError(f'Cannot inspect {path}: {command_failure(output)}')


def _check_path(ctx: Context, path: Path, as_root: bool, test: str, message: str) -> None:
    output = ctx.executor.run(['sh', '-c', test, 'sh', str(path)], as_root=as_root)
    if output.return_code != 0:
        raise OSError(f'{message} {path}: {command_failure(output)}')


def _check_removable(ctx: Context, path: Path, as_root: bool) -> None:
    if as_root:
        _check_path(ctx, path, True, _REMOVABLE, 'Cannot remove as a file:')
        return
    entry = path.lstat()
    if S_ISDIR(entry.st_mode):
        raise OSError(f'Cannot remove {path} as a file: it is a directory')
    parent = path.parent.stat()
    if parent.st_mode & S_ISVTX and os.geteuid() not in (0, parent.st_uid, entry.st_uid):
        raise OSError(f'Cannot remove {path}: sticky directory {path.parent}')


def _existing_parent(ctx: Context, path: Path, as_root: bool) -> Path:
    for parent in path.absolute().parents:
        if path_exists(ctx, parent, as_root=as_root):
            return parent
    raise OSError(f'No accessible parent directory for {path}')


@dataclass
class CheckDestination(Action):
    path: Path
    privilege: Privilege = Privilege.USER

    def dry_run(self, ctx: Context) -> Outcome:
        can_defer_root = self.privilege is not Privilege.USER and not ctx.is_root_available
        return self._check(ctx, can_defer_root)

    def _apply(self, ctx: Context) -> Outcome:
        return self._check(ctx, False)

    def _check(self, ctx: Context, can_defer_root: bool) -> Outcome:
        as_root = self.privilege.use_root(ctx) and not can_defer_root
        try:
            is_present = path_exists(ctx, self.path, as_root=as_root)
        except PermissionError:
            if can_defer_root:
                return Outcome(Status.NEED_ROOT)
            raise
        if is_present:
            return Outcome(Status.FAILED, f'Installation path already exists: {self.path}')
        return Outcome(Status.OK)


@dataclass
class File(Action):
    change: Create | Remove
    privilege: Privilege = Privilege.USER
    _undo_actions: list[Action] = field(default_factory=list, init=False)
    _staged_text: str | None = field(default=None, init=False)

    def dry_run(self, ctx: Context) -> Outcome:
        path = self.change.path
        needs_root = self.privilege is Privilege.ROOT and not ctx.is_root_available
        as_root = self.privilege.use_root(ctx) and not needs_root
        if isinstance(self.change, Remove):
            try:
                if not path_exists(ctx, path, as_root=as_root):
                    return Outcome(Status.OK)
            except PermissionError:
                if needs_root:
                    return Outcome(Status.NEED_ROOT)
                raise
        if needs_root:
            return Outcome(Status.NEED_ROOT)
        parent = _existing_parent(ctx, path, as_root) if isinstance(self.change, Create) else path.parent
        _check_path(ctx, parent, as_root, _ACCESS_PARENT, 'Cannot write or search directory')
        if isinstance(self.change, Remove):
            _check_removable(ctx, path, as_root)
        return Outcome(Status.CHECKED)

    def _apply(self, ctx: Context) -> Outcome:
        as_root = self.privilege.use_root(ctx)
        is_present = path_exists(ctx, self.change.path, as_root=as_root)
        if isinstance(self.change, Remove):
            if not is_present:
                return Outcome(Status.OK)
            return self._command('rm', '-f', '--', str(self.change.path)).apply(ctx)
        if is_present:
            return Outcome(Status.FAILED, f'Installation path already exists: {self.change.path}')
        return self._create(ctx, self.change, as_root)

    def _create(self, ctx: Context, change: Create, as_root: bool) -> Outcome:
        with tempfile.TemporaryDirectory() as directory:
            source = self._stage_source(ctx, change.source, Path(directory))
            for parent in reversed(change.path.absolute().parents):
                if not path_exists(ctx, parent, as_root=as_root):
                    self._undo_actions.append(self._command('sh', '-c', _REMOVE_DIRECTORY, 'sh', str(parent)))
            self._undo_actions.append(self._command('rm', '-f', '--', str(change.path)))
            ownership = ['-o', 'root', '-g', 'root'] if as_root else []
            return self._command(
                'install', '-D', '-m', f'{change.chmod:04o}', *ownership, '--', str(source), str(change.path),
            ).apply(ctx)

    def _stage_source(self, ctx: Context, source: Text | RunningExecutable, directory: Path) -> Path:
        if isinstance(source, RunningExecutable):
            if ctx.executable is None:
                raise OSError(errno.ENOENT, 'The path to the executable is required')
            return ctx.executable
        path = directory / 'source'
        value = source.resolve(ctx)
        self._staged_text = value
        path.write_text(value, encoding='utf-8')
        return path

    def file_content(self, ctx: Context) -> FileContent | None:
        if not isinstance(self.change, Create) or not isinstance(self.change.source, Text):
            return None
        try:
            text = self._staged_text if self._staged_text is not None else self.change.source.resolve(ctx)
        except (KeyError, OSError):
            # A preparation step may have failed before making the text available.
            return None
        return FileContent(self.change.path, text)

    def undo(self, ctx: Context) -> list[Outcome]:
        return apply_undo_actions(self._undo_actions, ctx)

    def _command(self, *argv: str) -> Run:
        return Run(Command([*argv], mutates_system=True), self.privilege)
