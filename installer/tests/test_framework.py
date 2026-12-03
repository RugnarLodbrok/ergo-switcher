from __future__ import annotations

import tempfile
import unittest
from dataclasses import dataclass, field
from io import StringIO
from pathlib import Path
from unittest.mock import patch

from installer_prototype.framework.actions import Action, Authenticate, Command, Run, apply_undo_actions
from installer_prototype.framework.files import CheckDestination, Create, File, Remove, Text
from installer_prototype.framework.model import (
    CommandOutput, Context, Executor, Outcome, Privilege, Status, SubprocessExecutor,
)
from installer_prototype.framework.runner import ConsoleReport, Mode, Plan, Report, Runner, Step
from installer_prototype.main.systemd import DisableAutostart, Manager, StartSwitcherSession, Unit


@dataclass
class _Executor(Executor):
    outputs: dict[str, CommandOutput] = field(default_factory=dict)
    calls: list[tuple[list[str], bool]] = field(default_factory=list)
    authentications: int = 0

    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput:
        self.calls.append((argv, as_root))
        return self.outputs.get(argv[0], CommandOutput(0))

    def authenticate(self) -> bool:
        self.authentications += 1
        return True


@dataclass
class _Report(Report):
    statuses: list[tuple[str, Status]] = field(default_factory=list)
    rollback: list[tuple[str, Status]] = field(default_factory=list)
    success: bool | None = None

    def step(self, step: Step, outcome: Outcome) -> None:
        self.statuses.append((step.id, outcome.status))

    def undo(self, step: Step, outcome: Outcome) -> None:
        self.rollback.append((outcome.message or step.id, outcome.status))

    def finish(self, success: bool) -> None:
        self.success = success


@dataclass
class _Result(Action):
    status: Status

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(self.status)

    def _apply(self, ctx: Context) -> Outcome:
        return Outcome(self.status)


@dataclass
class _PartialChange(Action):
    _undo_actions: list[Action] = field(default_factory=list, init=False)

    def dry_run(self, ctx: Context) -> Outcome:
        return Outcome(Status.SKIP)

    def _apply(self, ctx: Context) -> Outcome:
        self._undo_actions.extend([Run(Command(['undo-second'])), Run(Command(['undo-first']))])
        return Run(Command(['partial-change'], mutates_system=True)).apply(ctx)

    def undo(self, ctx: Context) -> list[Outcome]:
        return apply_undo_actions(self._undo_actions, ctx)


class _PartialInstallExecutor(SubprocessExecutor):
    def run(self, argv: list[str], *, as_root: bool = False) -> CommandOutput:
        output = super().run(argv, as_root=as_root)
        if argv[0] == 'install' and output.return_code == 0:
            return CommandOutput(1, stderr=b'install failed after writing the destination')
        return output


class RunnerTests(unittest.TestCase):
    def test_rolls_back_failed_step_before_earlier_steps_and_runs_finalizers(self) -> None:
        executor = _Executor({
            'partial-change': CommandOutput(1),
            'undo-first': CommandOutput(1),
        })
        report = _Report()
        plan = Plan(
            [
                Step('prepare', 'Prepare', Run(Command(['prepare']), undo_actions=[Run(Command(['undo-prepare']))])),
                Step('partial', 'Partly change state', _PartialChange()),
                Step('unused', 'Not reached', Run(Command(['unused']))),
            ],
            rollback_on_failure=True,
            rollback_finalizers=[Step('finalize', 'Finalize', Run(Command(['finalize'])))],
        )

        self.assertFalse(Runner().run(plan, Context(executor), Mode.APPLY, report))

        self.assertEqual(
            [argv[0] for argv, _ in executor.calls],
            ['prepare', 'partial-change', 'undo-first', 'undo-second', 'undo-prepare', 'finalize'],
        )
        self.assertEqual([status for _, status in report.rollback], [Status.FAILED, Status.OK, Status.OK, Status.OK])
        self.assertFalse(report.success)

    def test_warning_continues_to_check_and_failure_prevents_removal(self) -> None:
        executor = _Executor()
        report = _Report()
        plan = Plan([
            Step('stop', 'Stop service', _Result(Status.WARNING)),
            Step('confirm', 'Confirm stopped', _Result(Status.FAILED)),
            Step('remove', 'Remove file', Run(Command(['remove'], mutates_system=True))),
        ])

        self.assertFalse(Runner().run(plan, Context(executor), Mode.APPLY, report))

        self.assertEqual(report.statuses, [('stop', Status.WARNING), ('confirm', Status.FAILED)])
        self.assertEqual(executor.calls, [])

    def test_allowed_failure_continues_but_makes_the_plan_unsuccessful(self) -> None:
        report = _Report()
        plan = Plan([
            Step('first', 'Remove first file', _Result(Status.FAILED), allow_failure=True),
            Step('second', 'Remove second file', _Result(Status.OK)),
        ])

        self.assertFalse(Runner().run(plan, Context(_Executor()), Mode.APPLY, report))
        self.assertEqual(report.statuses, [('first', Status.FAILED), ('second', Status.OK)])

    def test_skips_steps_requiring_prior_mutations_in_dry_run(self) -> None:
        executor = _Executor()
        report = _Report()
        plan = Plan([
            Step('check', 'Check current state', Run(Command(['read']))),
            Step('verify', 'Check state after mutation', Run(Command(['verify'])), requires_prior_mutation=True),
        ])

        self.assertTrue(Runner().run(plan, Context(executor), Mode.DRY_RUN, report))
        self.assertEqual(executor.calls, [(['read'], False)])
        self.assertEqual(report.statuses, [('check', Status.OK), ('verify', Status.SKIP)])

    def test_interruption_rolls_back_preceding_actions(self) -> None:
        executor = _Executor()
        report = _Report()
        plan = Plan([
            Step('prepare', 'Prepare', Run(Command(['prepare']), undo_actions=[Run(Command(['undo']))])),
            Step('unused', 'Not reached', Run(Command(['unused']))),
        ], rollback_on_failure=True)

        success = Runner().run(plan, Context(executor), Mode.APPLY, report, is_interrupted=lambda: bool(executor.calls))

        self.assertFalse(success)
        self.assertEqual(executor.calls, [(['prepare'], False), (['undo'], False)])


class ActionTests(unittest.TestCase):
    def test_dry_run_skips_mutation_and_does_not_consume_action(self) -> None:
        executor = _Executor()
        ctx = Context(executor)
        run = Run(Command(['write'], mutates_system=True), undo_actions=[Run(Command(['undo']))])

        self.assertIs(run.dry_run(ctx).status, Status.SKIP)
        self.assertEqual(run.undo(ctx), [])
        self.assertEqual(executor.calls, [])
        self.assertIs(run.apply(ctx).status, Status.OK)
        self.assertEqual(executor.calls, [(['write'], False)])
        self.assertIs(run.undo(ctx)[0].status, Status.OK)

    def test_failed_apply_cannot_be_retried_on_the_same_instance(self) -> None:
        ctx = Context(_Executor(outputs={'write': CommandOutput(1)}))
        run = Run(Command(['write'], mutates_system=True), undo_actions=[Run(Command(['undo']))])

        self.assertIs(run.apply(ctx).status, Status.FAILED)
        self.assertEqual(run.undo(ctx), [])
        with self.assertRaises(RuntimeError):
            run.apply(ctx)

    def test_checks_stdout_after_trimming_command_output(self) -> None:
        executor = _Executor(outputs={'state': CommandOutput(0, b' enabled\n')})
        ctx = Context(executor, is_root_available=True)
        command = Command(['state'], expected_stdout='enabled')

        self.assertIs(Run(command, Privilege.ROOT).dry_run(ctx).status, Status.OK)
        self.assertEqual(executor.calls, [(['state'], True)])
        self.assertIs(Run(Command(['state'], expected_stdout='disabled')).dry_run(ctx).status, Status.FAILED)

    def test_dry_run_only_authenticates_when_requested(self) -> None:
        executor = _Executor()
        auth = Authenticate()

        self.assertIs(auth.dry_run(Context(executor)).status, Status.SKIP)
        self.assertEqual(executor.authentications, 0)
        ctx = Context(executor, is_root_requested=True)
        self.assertIs(auth.dry_run(ctx).status, Status.OK)
        self.assertTrue(ctx.is_root_available)


class VerboseReportTests(unittest.TestCase):
    def _run(
        self, plan: Plan, ctx: Context, mode: Mode, *, is_verbose: bool = True,
    ) -> tuple[bool, str]:
        stdout, stderr = StringIO(), StringIO()
        report = ConsoleReport(mode, stdout, stderr)
        success = Runner(is_verbose=is_verbose).run(plan, ctx, mode, report)
        return success, stdout.getvalue()

    def test_dry_run_displays_disable_ghost_after_actual_check(self) -> None:
        unit = Unit('example.service', Manager.USER)
        disabled = b'LoadState=loaded\nActiveState=inactive\nUnitFileState=disabled\nFragmentPath=/example\n'
        missing = b'LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\n'
        cases = (
            (CommandOutput(0, disabled), 'OK', 'SKIP', True),
            (CommandOutput(1, missing), 'MISSING OK', 'OK', True),
            (CommandOutput(0, b'incomplete output'), 'FAILED', 'FAILED', False),
        )
        for output, command_status, step_status, is_success in cases:
            with self.subTest(command_status=command_status):
                executor = _Executor({'systemctl': output})
                plan = Plan([Step('disable', 'Disable unit', DisableAutostart(unit))])
                success, stdout = self._run(plan, Context(executor), Mode.DRY_RUN)
                self.assertEqual(success, is_success)
                self.assertIn(f'Disable unit ... [{step_status}]\n', stdout)
                self.assertIn(
                    f'┌─ Commands\n│ {" ".join(unit.show_argv())} ... [{command_status}]\n'
                    '│ systemctl --user disable example.service ... [SKIP]\n└─',
                    stdout,
                )
                self.assertEqual(executor.calls, [(unit.show_argv(), False)])

    def test_apply_shows_authentication_and_refined_command_status(self) -> None:
        executor = _Executor({'verify': CommandOutput(0, b'wrong')})
        ctx = Context(executor)
        plan = Plan([
            Step('auth', 'Authenticate', Authenticate()),
            Step('verify', 'Verify', Run(Command(['verify', 'a b'], expected_stdout='right'), Privilege.ROOT)),
        ])
        success, stdout = self._run(plan, ctx, Mode.APPLY)
        self.assertFalse(success)
        self.assertTrue(ctx.is_root_available)
        self.assertIs(ctx.executor, executor)
        self.assertIn('┌─ Commands\n│ sudo -v ... [OK]\n└─', stdout)
        self.assertIn("┌─ Commands\n│ sudo -n -- verify 'a b' ... [FAILED]\n└─", stdout)

    def test_records_launch_failure_and_keeps_repeated_calls_distinct(self) -> None:
        output = CommandOutput(0)
        ctx = Context(_Executor({'check': output}))
        with ctx.step_executor() as proxy:
            first = ctx.executor.run(['check'])
            ctx.executor.run(['check'])
            ctx.set_command_status(first, Status.MISSING)
            with patch.object(_Executor, 'run', side_effect=FileNotFoundError('missing program')):
                with self.assertRaises(FileNotFoundError):
                    ctx.executor.run(['missing'])
        self.assertEqual([call.status for call in proxy.calls], [Status.MISSING, Status.OK, Status.FAILED])
        self.assertIsInstance(proxy.calls[-1].error, FileNotFoundError)
        with ctx.step_executor() as next_proxy:
            self.assertEqual(next_proxy.calls, [])

    def test_dry_run_shows_creation_text_despite_occupied_destination(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'unit'
            path.write_text('already installed\n', encoding='utf-8')
            plan = Plan([
                Step('check', 'Check destination', CheckDestination(path)),
                Step('create', 'Create unit', File(Create(path, Text('prepared\n\ncontent\n'), 0o644))),
                Step('remove', 'Remove unit', File(Remove(path))),
            ])
            success, stdout = self._run(plan, Context(_Executor()), Mode.DRY_RUN)
            self.assertFalse(success)
            self.assertIn('Check destination ... [FAILED]', stdout)
            self.assertIn('Create unit ... [CHECK OK]', stdout)
            self.assertIn(f'┌─ {path}\n│ prepared\n│\n│ content\n└─', stdout)
            self.assertEqual(stdout.count(f'┌─ {path}'), 1)
            self.assertEqual(path.read_text(encoding='utf-8'), 'already installed\n')

    def test_rollback_groups_commands_and_prints_one_separator(self) -> None:
        session = Unit('session.service', Manager.USER)
        system = Unit('system.service', Manager.SYSTEM)
        plan = Plan(
            [
                Step('start', 'Start units', StartSwitcherSession(session, system)),
                Step('fail', 'Fail', Run(Command(['fail']))),
            ],
            rollback_on_failure=True,
            rollback_finalizers=[Step('reload', 'Reload', Run(Command(['reload'])))],
        )
        success, stdout = self._run(plan, Context(_Executor({'fail': CommandOutput(1)})), Mode.APPLY)
        self.assertFalse(success)
        _, rollback = stdout.split('---ROLLBACK---\n')
        self.assertIn(
            'Rollback: Start units\n┌─ Commands\n'
            '│ systemctl --user stop session.service ... [OK]\n'
            '│ sudo -n -- systemctl --system stop system.service ... [OK]\n└─',
            rollback,
        )
        self.assertIn('Rollback: Reload\n┌─ Commands\n│ reload ... [OK]\n└─', rollback)

    def test_color_dims_command_block_and_highlights_sudo_prefix(self) -> None:
        stdout = StringIO()
        step = Step('verify', 'Verify', Run(Command(['verify']), Privilege.ROOT))
        with patch.object(stdout, 'isatty', return_value=True), patch.dict(
            'os.environ', {'TERM': 'xterm-256color'}, clear=True,
        ):
            report = ConsoleReport(Mode.APPLY, stdout, StringIO())
            Runner(is_verbose=True).run(Plan([step]), Context(_Executor()), Mode.APPLY, report)
        output = stdout.getvalue()
        self.assertIn('\x1b[2m┌─ Commands\n│ \x1b[38;5;172msudo -n --\x1b[39m verify', output)
        self.assertIn('[\x1b[32mOK\x1b[39m]\n└─\x1b[0m\nOperation complete.', output)

    def test_plain_report_keeps_command_block_hidden(self) -> None:
        plan = Plan([Step('check', 'Check', Run(Command(['check'])))])
        success, stdout = self._run(plan, Context(_Executor()), Mode.APPLY, is_verbose=False)
        self.assertTrue(success)
        self.assertEqual(stdout, 'Check ... [OK]\nOperation complete.\n')


class FileTests(unittest.TestCase):
    def test_busy_destination_does_not_skip_dry_run_permissions_check(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'occupied'
            path.write_text('existing', encoding='utf-8')
            report = _Report()
            plan = Plan([
                Step('free', 'Check destination', CheckDestination(path)),
                Step('create', 'Check creation prerequisites', File(Create(path, Text('new'), 0o644))),
            ])

            self.assertFalse(Runner().run(plan, Context(SubprocessExecutor()), Mode.DRY_RUN, report))
            self.assertEqual(path.read_text(encoding='utf-8'), 'existing')

        self.assertEqual(report.statuses, [('free', Status.FAILED), ('create', Status.CHECKED)])

    def test_create_checks_nearest_existing_parent_without_creating_directories(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'missing' / 'nested' / 'file'
            action = File(Create(path, Text('content'), 0o644))

            self.assertIs(action.dry_run(Context(SubprocessExecutor())).status, Status.CHECKED)
            self.assertFalse(path.parents[1].exists())

    def test_root_file_check_defers_without_running_privileged_commands(self) -> None:
        executor = _Executor()
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'protected'
            action = File(Create(path, Text('content'), 0o644), Privilege.ROOT)

            self.assertIs(action.dry_run(Context(executor)).status, Status.NEED_ROOT)
            self.assertIs(File(Remove(path), Privilege.ROOT).dry_run(Context(executor)).status, Status.OK)

        self.assertEqual(executor.calls, [])

    def test_create_rollback_removes_file_and_only_new_directories(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            existing = Path(directory) / 'existing'
            existing.mkdir()
            path = existing / 'new' / 'nested' / 'file'
            file = File(Create(path, Text('installed'), 0o640))
            ctx = Context(SubprocessExecutor())

            self.assertIs(file.apply(ctx).status, Status.OK)
            self.assertEqual(path.read_text(encoding='utf-8'), 'installed')
            self.assertEqual(path.stat().st_mode & 0o777, 0o640)
            self.assertTrue(all(result.status is Status.OK for result in file.undo(ctx)))
            self.assertEqual([*existing.iterdir()], [])

    def test_create_rollback_also_cleans_up_after_failed_install(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'new' / 'file'
            file = File(Create(path, Text('partially installed'), 0o644))
            plan = Plan([Step('create', 'Create file', file)], rollback_on_failure=True)
            report = _Report()

            self.assertFalse(Runner().run(plan, Context(_PartialInstallExecutor()), Mode.APPLY, report))

            self.assertFalse(path.parent.exists())
            self.assertEqual(report.statuses, [('create', Status.FAILED)])
            self.assertEqual([status for _, status in report.rollback], [Status.OK, Status.OK])

    def test_remove_dry_run_rejects_directory_and_preserves_entry(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'directory'
            path.mkdir()
            plan = Plan([Step('remove', 'Remove file', File(Remove(path)))])
            report = _Report()

            self.assertFalse(Runner().run(plan, Context(SubprocessExecutor()), Mode.DRY_RUN, report))
            self.assertTrue(path.is_dir())
            self.assertEqual(report.statuses, [('remove', Status.FAILED)])
