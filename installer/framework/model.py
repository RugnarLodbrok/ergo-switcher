from __future__ import annotations

import subprocess
from collections.abc import Iterator
from contextlib import contextmanager
from dataclasses import dataclass, replace
from enum import Enum
from pathlib import Path
from typing import Protocol

SUDO_PREFIX = ('sudo', '-n', '--')
SUDO_AUTH = ('sudo', '-v')


class Status(Enum):
    OK = 'OK'
    CHECKED = 'CHECK OK'
    MISSING_OK = 'MISSING OK'
    SKIP = 'SKIP'
    NEED_ROOT = 'SKIP, NEED ROOT'
    MISSING = 'MISSING'
    WARNING = 'WARNING'
    FAILED = 'FAILED'


@dataclass(frozen=True)
class Outcome:
    status: Status
    message: str | None = None


@dataclass(frozen=True)
class CommandOutput:
    return_code: int | None
    stdout: bytes = b''
    stderr: bytes = b''


class Executor(Protocol):
    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput: ...
    def authenticate(self) -> bool: ...


class SubprocessExecutor(Executor):
    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput:
        command = [*SUDO_PREFIX, *argv] if as_root else argv
        process = subprocess.run(command, capture_output=True, check=False)
        code = process.returncode if process.returncode >= 0 else None
        return CommandOutput(code, process.stdout, process.stderr)

    def authenticate(self) -> bool:
        return subprocess.run([*SUDO_AUTH], check=False).returncode == 0


@dataclass
class CommandCall:
    argv: tuple[str, ...]
    status: Status
    output: CommandOutput | None = None
    error: OSError | None = None

    @classmethod
    def skipped(cls, argv: list[str], *, as_root: bool = False) -> CommandCall:
        return cls((*SUDO_PREFIX, *argv) if as_root else tuple(argv), Status.SKIP)


class StepExecutor(Executor):
    def __init__(self, executor: Executor) -> None:
        self._executor = executor
        self.calls: list[CommandCall] = []

    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput:
        call = CommandCall((*SUDO_PREFIX, *argv) if as_root else tuple(argv), Status.FAILED)
        self.calls.append(call)
        # A delegate can reuse the same result object across invocations.
        try:
            output = replace(self._executor.run(argv, as_root=as_root))
        except OSError as error:
            call.error = error
            raise
        call.output = output
        if output.return_code == 0:
            call.status = Status.OK
        return output

    def authenticate(self) -> bool:
        call = CommandCall(SUDO_AUTH, Status.FAILED)
        self.calls.append(call)
        try:
            is_authenticated = self._executor.authenticate()
        except OSError as error:
            call.error = error
            raise
        if is_authenticated:
            call.status = Status.OK
        return is_authenticated

    def set_command_status(self, output: CommandOutput, status: Status) -> None:
        for call in reversed(self.calls):
            if call.output is output:
                call.status = status
                return


@dataclass
class Context:
    executor: Executor
    is_root_requested: bool = False
    is_root_available: bool = False
    executable: Path | None = None

    @contextmanager
    def step_executor(self) -> Iterator[StepExecutor]:
        executor = self.executor
        proxy = StepExecutor(executor)
        self.executor = proxy
        try:
            yield proxy
        finally:
            self.executor = executor

    def set_command_status(self, output: CommandOutput, status: Status) -> None:
        if isinstance(self.executor, StepExecutor):
            self.executor.set_command_status(output, status)


class Privilege(Enum):
    USER = 'user'
    ROOT = 'root'
    ROOT_IF_AVAILABLE = 'root_if_available'

    def use_root(self, ctx: Context) -> bool:
        return self is self.ROOT or (self is self.ROOT_IF_AVAILABLE and ctx.is_root_available)
