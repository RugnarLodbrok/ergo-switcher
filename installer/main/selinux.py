from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

from ..framework.actions import Action, ActionReadOnly, Command, Run, command_failure
from ..framework.model import CommandCall, Context, Outcome, Privilege, Status
from .environment import InstallerContext

_MATCHPATHCON = 'matchpathcon'
_RESTORECON = 'restorecon'


def _tool_available(ctx: InstallerContext, tool: str, as_root: bool) -> bool:
    output = ctx.executor.run(['sh', '-c', 'command -v "$1"', 'sh', tool], as_root=as_root)
    if output.return_code == 0:
        return True
    if output.return_code == 1 and not output.stderr:
        ctx.set_command_status(output, Status.MISSING)
        return False
    raise OSError(f'Cannot locate {tool}: {command_failure(output)}')


@dataclass
class CheckSelinux(ActionReadOnly):
    path: Path

    def _apply(self, ctx: InstallerContext) -> Outcome:
        if not _tool_available(ctx, _MATCHPATHCON, False):
            ctx.selinux_tool_missing = _MATCHPATHCON
            return Outcome(Status.OK)
        if ctx.is_root_available and not _tool_available(ctx, _RESTORECON, True):
            ctx.selinux_tool_missing = _RESTORECON
            return Outcome(Status.OK)
        output = ctx.executor.run([_MATCHPATHCON, '--', str(self.path)])
        if output.return_code is None:
            return Outcome(Status.FAILED, command_failure(output))
        if output.return_code != 0:
            return Outcome(Status.OK)
        if not ctx.is_root_available:
            return Outcome(Status.NEED_ROOT)
        ctx.is_selinux_available = True
        return Outcome(Status.OK)


@dataclass
class LabelSelinux(Action):
    path: Path
    is_verify: bool = False

    def dry_run(self, ctx: InstallerContext) -> Outcome:
        return self._skipped(ctx)

    def ghost_commands(self, ctx: Context, outcome: Outcome) -> tuple[CommandCall, ...]:
        return (self._command().ghost_command(ctx),)

    def _apply(self, ctx: InstallerContext) -> Outcome:
        if not ctx.is_selinux_available:
            return self._skipped(ctx)
        return self._command().apply(ctx)

    def _command(self) -> Run:
        if self.is_verify:
            return Run(Command([_MATCHPATHCON, '-V', '--', str(self.path)]))
        return Run(Command([_RESTORECON, str(self.path)], mutates_system=True), Privilege.ROOT)

    def _skipped(self, ctx: InstallerContext) -> Outcome:
        if ctx.selinux_tool_missing and not self.is_verify:
            return Outcome(Status.WARNING, f'SELinux labeling skipped: {ctx.selinux_tool_missing} not found')
        return Outcome(Status.SKIP)
