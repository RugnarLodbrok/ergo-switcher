use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) mod files;
pub(crate) mod report;

static NEXT_CALL_ID: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    Ok,
    Checked,
    MissingOk,
    Skip,
    NeedRoot,
    Missing,
    Warning,
    Failed,
}

#[derive(Debug, Eq, PartialEq)]
pub struct Outcome {
    pub status: Status,
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct CommandOutput {
    pub return_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    call_id: Option<usize>,
}

impl CommandOutput {
    pub fn new(return_code: Option<i32>, stdout: Vec<u8>, stderr: Vec<u8>) -> Self {
        Self {
            return_code,
            stdout,
            stderr,
            call_id: None,
        }
    }
}

pub trait Executor {
    fn run(&mut self, argv: &[OsString], is_root: bool) -> io::Result<CommandOutput>;
    fn authenticate(&mut self) -> io::Result<bool>;
}

pub struct ProcessExecutor;

impl Executor for ProcessExecutor {
    fn run(&mut self, argv: &[OsString], is_root: bool) -> io::Result<CommandOutput> {
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| io::Error::other("empty command"))?;
        let mut command = if is_root {
            let mut command = Command::new("sudo");
            command.args(["-n", "--"]).arg(program);
            command
        } else {
            Command::new(program)
        };
        let output = command.args(args).process_group(0).output()?;
        Ok(CommandOutput {
            return_code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
            call_id: None,
        })
    }

    fn authenticate(&mut self) -> io::Result<bool> {
        Ok(Command::new("sudo").arg("-v").status()?.success())
    }
}

#[derive(Debug)]
pub struct CommandCall {
    pub argv: Vec<OsString>,
    pub status: Status,
    pub output: Option<CommandOutput>,
    pub error: Option<String>,
}

fn format_argv(argv: &[OsString]) -> String {
    argv.iter()
        .map(|arg| {
            let value = arg.to_string_lossy();
            if !value.is_empty()
                && value
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c))
            {
                value.into_owned()
            } else {
                format!("'{}'", value.replace('\'', "'\"'\"'"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl CommandCall {
    pub(crate) fn skipped(argv: Vec<OsString>) -> Self {
        Self {
            argv,
            status: Status::Skip,
            output: None,
            error: None,
        }
    }
}

pub struct StepExecutor {
    inner: Box<dyn Executor>,
    calls: Vec<CommandCall>,
    call_ids: Vec<usize>,
}

impl StepExecutor {
    pub fn new(inner: Box<dyn Executor>) -> Self {
        Self {
            inner,
            calls: Vec::new(),
            call_ids: Vec::new(),
        }
    }

    fn start(&mut self, argv: Vec<OsString>) -> usize {
        let id = NEXT_CALL_ID.fetch_add(1, Ordering::Relaxed);
        self.call_ids.push(id);
        self.calls.push(CommandCall {
            argv,
            status: Status::Failed,
            output: None,
            error: None,
        });
        id
    }

    pub fn set_command_status(&mut self, output: &CommandOutput, status: Status) {
        if let Some(index) = self
            .call_ids
            .iter()
            .position(|id| Some(*id) == output.call_id)
        {
            self.calls[index].status = status;
        }
    }

    fn take_calls(&mut self) -> Vec<CommandCall> {
        self.call_ids.clear();
        std::mem::take(&mut self.calls)
    }
}

impl Executor for StepExecutor {
    fn run(&mut self, argv: &[OsString], is_root: bool) -> io::Result<CommandOutput> {
        let mut actual = Vec::new();
        if is_root {
            actual.extend(["sudo", "-n", "--"].map(OsString::from));
        }
        actual.extend_from_slice(argv);
        let id = self.start(actual);
        let call = self.calls.last_mut().expect("call just recorded");
        match self.inner.run(argv, is_root) {
            Ok(mut output) => {
                output.call_id = Some(id);
                if output.return_code == Some(0) {
                    call.status = Status::Ok;
                }
                call.output = Some(output.clone());
                Ok(output)
            }
            Err(error) => {
                call.error = Some(error.to_string());
                Err(error)
            }
        }
    }

    fn authenticate(&mut self) -> io::Result<bool> {
        self.start(["sudo", "-v"].map(OsString::from).to_vec());
        let call = self.calls.last_mut().expect("call just recorded");
        match self.inner.authenticate() {
            Ok(is_authenticated) => {
                if is_authenticated {
                    call.status = Status::Ok;
                }
                Ok(is_authenticated)
            }
            Err(error) => {
                call.error = Some(error.to_string());
                Err(error)
            }
        }
    }
}

pub struct Context {
    pub executor: StepExecutor,
    pub is_root_requested: bool,
    pub is_root_available: bool,
    pub executable: Option<File>,
    pub temp_dir: std::path::PathBuf,
    pub effective_uid: u32,
}

pub trait ActionLogic {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome>;
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome>;

    fn undo(&mut self, _ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        Ok(Vec::new())
    }

    fn ghost_commands(&self, _ctx: &Context, _outcome: &Outcome) -> Vec<CommandCall> {
        Vec::new()
    }
    fn file_content(&self, _ctx: &Context) -> Option<FileContent> {
        None
    }
}

pub trait ActionReadOnly {
    fn check(&mut self, ctx: &mut Context) -> io::Result<Outcome>;
}

impl<T: ActionReadOnly> ActionLogic for T {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx)
    }

    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx)
    }
}

pub struct Action {
    inner: Box<dyn ActionLogic>,
    is_apply_started: bool,
}

pub struct Authenticate;

impl Authenticate {
    fn authenticate(ctx: &mut Context) -> io::Result<Outcome> {
        ctx.is_root_available = ctx.executor.authenticate()?;
        Ok(if ctx.is_root_available {
            Outcome {
                status: Status::Ok,
                message: None,
            }
        } else {
            Outcome {
                status: Status::Failed,
                message: Some("sudo authentication failed or was cancelled".into()),
            }
        })
    }
}

impl ActionLogic for Authenticate {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if !ctx.is_root_requested {
            return Ok(Outcome {
                status: Status::Skip,
                message: None,
            });
        }
        Self::authenticate(ctx)
    }

    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        Self::authenticate(ctx)
    }

    fn ghost_commands(&self, _ctx: &Context, outcome: &Outcome) -> Vec<CommandCall> {
        if outcome.status == Status::Skip {
            vec![CommandCall::skipped(vec!["sudo".into(), "-v".into()])]
        } else {
            Vec::new()
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Privilege {
    User,
    Root,
    RootIfAvailable,
}

impl Privilege {
    fn use_root(self, ctx: &Context) -> bool {
        self == Self::Root || (self == Self::RootIfAvailable && ctx.is_root_available)
    }
}

pub struct CommandSpec {
    pub argv: Vec<OsString>,
    pub mutates_system: bool,
    pub expected_stdout: Option<String>,
}

pub struct Run {
    pub command: CommandSpec,
    pub privilege: Privilege,
    pub undo_actions: Vec<Action>,
    is_undo_armed: bool,
}

impl Run {
    pub fn new(command: CommandSpec, privilege: Privilege, undo_actions: Vec<Action>) -> Self {
        Self {
            command,
            privilege,
            undo_actions,
            is_undo_armed: false,
        }
    }

    fn run_command(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let description = format_argv(&self.command.argv);
        let output = match ctx
            .executor
            .run(&self.command.argv, self.privilege.use_root(ctx))
        {
            Ok(output) => output,
            Err(error) => {
                return Ok(Outcome {
                    status: Status::Failed,
                    message: Some(format!("{description}: {error}")),
                });
            }
        };
        if output.return_code != Some(0) {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let message = if detail.is_empty() {
                match output.return_code {
                    Some(code) => format!("Command exited with status {code}"),
                    None => "Command terminated without an exit code".into(),
                }
            } else {
                detail
            };
            return Ok(Outcome {
                status: Status::Failed,
                message: Some(format!("{description}: {message}")),
            });
        }
        if let Some(expected) = &self.command.expected_stdout {
            let is_whitespace = |byte: &u8| byte.is_ascii_whitespace() || *byte == b'\x0b';
            let start = output
                .stdout
                .iter()
                .position(|byte| !is_whitespace(byte))
                .unwrap_or(output.stdout.len());
            let end = output
                .stdout
                .iter()
                .rposition(|byte| !is_whitespace(byte))
                .map_or(start, |index| index + 1);
            let actual = String::from_utf8_lossy(&output.stdout[start..end]);
            if actual != expected.as_str() {
                ctx.executor.set_command_status(&output, Status::Failed);
                return Ok(Outcome {
                    status: Status::Failed,
                    message: Some(format!(
                        "{description}: expected {expected:?}, got {actual:?}"
                    )),
                });
            }
        }
        Ok(Outcome {
            status: Status::Ok,
            message: Some(description),
        })
    }
}

impl ActionLogic for Run {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if self.command.mutates_system {
            return Ok(Outcome {
                status: Status::Skip,
                message: None,
            });
        }
        if self.privilege == Privilege::Root && !ctx.is_root_available {
            return Ok(Outcome {
                status: Status::NeedRoot,
                message: None,
            });
        }
        self.run_command(ctx)
    }

    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let outcome = self.run_command(ctx)?;
        self.is_undo_armed = outcome.status == Status::Ok;
        Ok(outcome)
    }

    fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        if !self.is_undo_armed {
            return Ok(Vec::new());
        }
        Ok(self
            .undo_actions
            .iter_mut()
            .rev()
            .map(|action| {
                action.apply(ctx).unwrap_or_else(|error| Outcome {
                    status: Status::Failed,
                    message: Some(error.to_string()),
                })
            })
            .collect())
    }

    fn ghost_commands(&self, ctx: &Context, outcome: &Outcome) -> Vec<CommandCall> {
        if matches!(outcome.status, Status::Skip | Status::NeedRoot) {
            let mut argv = Vec::new();
            if self.privilege.use_root(ctx) {
                argv.extend(["sudo", "-n", "--"].map(OsString::from));
            }
            argv.extend_from_slice(&self.command.argv);
            vec![CommandCall::skipped(argv)]
        } else {
            Vec::new()
        }
    }
}

impl Action {
    pub fn new(inner: Box<dyn ActionLogic>) -> Self {
        Self {
            inner,
            is_apply_started: false,
        }
    }

    pub fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.inner.dry_run(ctx)
    }

    pub fn apply(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        assert!(!self.is_apply_started, "Action.apply() already called");
        self.is_apply_started = true;
        self.inner.apply_impl(ctx)
    }

    pub fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        self.inner.undo(ctx)
    }

    fn ghost_commands(&self, ctx: &Context, outcome: &Outcome) -> Vec<CommandCall> {
        self.inner.ghost_commands(ctx, outcome)
    }
    fn file_content(&self, ctx: &Context) -> Option<FileContent> {
        self.inner.file_content(ctx)
    }
}

pub struct Step {
    pub id: String,
    pub title: String,
    pub action: Action,
    pub requires_prior_mutation: bool,
    pub allow_failure: bool,
}

impl Step {
    pub fn new(id: impl Into<String>, title: impl Into<String>, action: Action) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            action,
            requires_prior_mutation: false,
            allow_failure: false,
        }
    }
}

#[derive(Default)]
pub struct Plan {
    pub steps: Vec<Step>,
    pub rollback_on_failure: bool,
    pub rollback_finalizers: Vec<Step>,
}

pub trait Report {
    fn step(&mut self, step: &Step, outcome: &Outcome);
    fn undo(&mut self, step: &Step, outcome: &Outcome);
    fn finish(&mut self, is_success: bool);
    fn startup_error(&mut self, _error: &io::Error) {}

    fn step_calls(&mut self, _step: &Step, _calls: &[CommandCall]) {}
    fn undo_calls(&mut self, _step: &Step, _calls: &[CommandCall]) {}
    fn record_undo(&mut self, _step: &Step, _outcomes: &[Outcome]) {}
    fn verbose_step(&mut self, step: &Step, outcome: &Outcome, _details: &StepDetails) {
        self.step(step, outcome);
    }
    fn verbose_undo(&mut self, step: &Step, outcomes: &[Outcome], _calls: &[CommandCall]) {
        for outcome in outcomes {
            self.undo(step, outcome);
        }
    }
}

pub struct FileContent {
    pub path: std::path::PathBuf,
    pub text: String,
}
pub struct StepDetails {
    pub calls: Vec<CommandCall>,
    pub ghosts: Vec<CommandCall>,
    pub file: Option<FileContent>,
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Mode {
    DryRun,
    Apply,
}

#[derive(Default)]
pub struct Runner {
    pub is_verbose: bool,
}

impl Runner {
    pub fn run(
        &self,
        plan: &mut Plan,
        ctx: &mut Context,
        mode: Mode,
        report: &mut dyn Report,
        is_interrupted: &dyn Fn() -> bool,
    ) -> bool {
        let mut is_success = true;
        let mut entered = 0;
        for step in &mut plan.steps {
            if mode == Mode::Apply {
                if is_interrupted() {
                    is_success = false;
                    break;
                }
                entered += 1;
            }
            ctx.executor.take_calls();
            let outcome = Self::execute(step, ctx, mode);
            let calls = ctx.executor.take_calls();
            if self.is_verbose {
                let ghosts = if mode == Mode::DryRun {
                    step.action.ghost_commands(ctx, &outcome)
                } else {
                    Vec::new()
                };
                let details = StepDetails {
                    calls,
                    ghosts,
                    file: step.action.file_content(ctx),
                };
                report.verbose_step(step, &outcome, &details);
                report.step_calls(step, &details.calls);
            } else {
                report.step(step, &outcome);
                report.step_calls(step, &calls);
            }
            if outcome.status == Status::Failed {
                is_success = false;
                if mode == Mode::Apply && !step.allow_failure {
                    break;
                }
            }
        }
        if mode == Mode::Apply {
            is_success &= !is_interrupted();
            if !is_success && plan.rollback_on_failure {
                self.rollback(plan, entered, ctx, report);
            }
        }
        report.finish(is_success);
        is_success
    }

    fn rollback(
        &self,
        plan: &mut Plan,
        entered: usize,
        ctx: &mut Context,
        report: &mut dyn Report,
    ) {
        let mut is_undo_attempted = false;
        for step in plan.steps[..entered].iter_mut().rev() {
            ctx.executor.take_calls();
            let outcomes = step.action.undo(ctx).unwrap_or_else(|error| {
                vec![Outcome {
                    status: Status::Failed,
                    message: Some(error.to_string()),
                }]
            });
            is_undo_attempted |= !outcomes.is_empty();
            let calls = ctx.executor.take_calls();
            report.record_undo(step, &outcomes);
            if self.is_verbose {
                if !outcomes.is_empty() || !calls.is_empty() {
                    report.verbose_undo(step, &outcomes, &calls);
                }
            } else {
                for outcome in &outcomes {
                    report.undo(step, outcome);
                }
            }
            report.undo_calls(step, &calls);
        }
        if is_undo_attempted {
            for step in &mut plan.rollback_finalizers {
                ctx.executor.take_calls();
                let outcome = Self::execute(step, ctx, Mode::Apply);
                let calls = ctx.executor.take_calls();
                report.record_undo(step, std::slice::from_ref(&outcome));
                if self.is_verbose {
                    report.verbose_undo(step, std::slice::from_ref(&outcome), &calls);
                } else {
                    report.undo(step, &outcome);
                }
                report.undo_calls(step, &calls);
            }
        }
    }

    fn execute(step: &mut Step, ctx: &mut Context, mode: Mode) -> Outcome {
        let result = match mode {
            Mode::Apply => step.action.apply(ctx),
            Mode::DryRun if step.requires_prior_mutation => {
                return Outcome {
                    status: Status::Skip,
                    message: None,
                };
            }
            Mode::DryRun => step.action.dry_run(ctx),
        };
        result.unwrap_or_else(|error| Outcome {
            status: Status::Failed,
            message: Some(error.to_string()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;
    use std::rc::Rc;

    struct FakeExecutor;

    struct DeniedExecutor;
    impl Executor for DeniedExecutor {
        fn run(&mut self, _argv: &[OsString], _is_root: bool) -> io::Result<CommandOutput> {
            Ok(CommandOutput::new(
                Some(0),
                b"\x0bready\x0b".to_vec(),
                vec![],
            ))
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            Ok(false)
        }
    }

    fn run_action(
        is_mutation: bool,
        privilege: Privilege,
        expected: Option<&str>,
        undo_actions: Vec<Action>,
    ) -> Action {
        Action::new(Box::new(Run::new(
            CommandSpec {
                argv: vec!["program".into()],
                mutates_system: is_mutation,
                expected_stdout: expected.map(str::to_owned),
            },
            privilege,
            undo_actions,
        )))
    }

    #[test]
    fn authenticate_obeys_mode_and_root_request() {
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(FakeExecutor));
        let mut action = Action::new(Box::new(Authenticate));
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Skip);
        assert!(ctx.executor.calls.is_empty());
        ctx.is_root_requested = true;
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Ok);
        assert!(ctx.is_root_available);
        ctx.is_root_available = false;
        ctx.is_root_requested = false;
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Ok);
        assert!(ctx.is_root_available);
    }

    #[test]
    fn denied_authentication_and_vertical_tab_stdout() {
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(DeniedExecutor));
        ctx.is_root_requested = true;
        ctx.is_root_available = true;
        assert_eq!(
            Action::new(Box::new(Authenticate))
                .dry_run(&mut ctx)
                .unwrap()
                .status,
            Status::Failed
        );
        assert!(!ctx.is_root_available);
        assert_eq!(
            run_action(false, Privilege::User, Some("ready"), vec![])
                .apply(&mut ctx)
                .unwrap()
                .status,
            Status::Ok
        );
    }

    #[test]
    fn run_checks_privileges_stdout_and_skips_mutations() {
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(FakeExecutor));
        assert_eq!(
            run_action(true, Privilege::User, None, vec![])
                .dry_run(&mut ctx)
                .unwrap()
                .status,
            Status::Skip
        );
        assert_eq!(
            run_action(false, Privilege::Root, None, vec![])
                .dry_run(&mut ctx)
                .unwrap()
                .status,
            Status::NeedRoot
        );
        assert!(ctx.executor.calls.is_empty());
        assert_eq!(
            run_action(false, Privilege::RootIfAvailable, None, vec![])
                .dry_run(&mut ctx)
                .unwrap()
                .status,
            Status::Ok
        );
        assert_eq!(ctx.executor.calls[0].argv[0], "program");
        ctx.is_root_available = true;
        assert_eq!(
            run_action(false, Privilege::RootIfAvailable, Some("wrong"), vec![])
                .dry_run(&mut ctx)
                .unwrap()
                .status,
            Status::Failed
        );
        assert_eq!(ctx.executor.calls[1].argv[0], "sudo");
        assert_eq!(ctx.executor.calls[1].status, Status::Failed);
        assert_eq!(
            run_action(false, Privilege::Root, Some("�"), vec![])
                .apply(&mut ctx)
                .unwrap()
                .status,
            Status::Ok
        );
    }

    #[test]
    fn run_undo_is_armed_by_success_and_continues_in_reverse_after_error() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(false));
        let first = recorded_step("first", &events, &interrupted, false, false, false).action;
        let second = recorded_step("second", &events, &interrupted, true, false, false).action;
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(FakeExecutor));
        let mut action = run_action(false, Privilege::User, None, vec![first, second]);
        assert!(action.undo(&mut ctx).unwrap().is_empty());
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Ok);
        let outcomes = action.undo(&mut ctx).unwrap();
        assert_eq!(
            outcomes.iter().map(|o| o.status).collect::<Vec<_>>(),
            [Status::Failed, Status::Ok]
        );
        assert_eq!(*events.borrow(), ["apply second", "apply first"]);
    }

    #[test]
    fn run_does_not_arm_undo_after_dry_run_or_failed_apply() {
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(FakeExecutor));
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(false));
        let undo = recorded_step("undo", &events, &interrupted, false, false, false).action;
        let mut dry_action = run_action(false, Privilege::User, None, vec![undo]);
        assert_eq!(dry_action.dry_run(&mut ctx).unwrap().status, Status::Ok);
        assert!(dry_action.undo(&mut ctx).unwrap().is_empty());
        let undo = recorded_step("undo", &events, &interrupted, false, false, false).action;
        let mut action = run_action(false, Privilege::User, Some("wrong"), vec![undo]);
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Failed);
        assert!(action.undo(&mut ctx).unwrap().is_empty());
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Failed);
        assert!(action.undo(&mut ctx).unwrap().is_empty());
    }

    struct CommandAction {
        nested: Option<Action>,
        is_failure: bool,
    }

    impl ActionLogic for CommandAction {
        fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
            self.apply_impl(ctx)
        }
        fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
            ctx.executor.run(&["outer".into()], false)?;
            if let Some(action) = &mut self.nested {
                action.apply(ctx)?;
            }
            ctx.executor.run(&["after".into()], false)?;
            Ok(Outcome {
                status: if self.is_failure {
                    Status::Failed
                } else {
                    Status::Ok
                },
                message: None,
            })
        }
        fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
            ctx.executor.run(&["undo".into()], false)?;
            Ok(vec![Outcome {
                status: Status::Ok,
                message: None,
            }])
        }
    }

    #[test]
    fn runner_records_nested_commands_and_separates_undo_and_finalizer() {
        let nested = Action::new(Box::new(CommandAction {
            nested: None,
            is_failure: false,
        }));
        let action = Action::new(Box::new(CommandAction {
            nested: Some(nested),
            is_failure: true,
        }));
        let finalizer = Action::new(Box::new(CommandAction {
            nested: None,
            is_failure: false,
        }));
        let mut plan = Plan {
            steps: vec![Step::new("step", "Step", action)],
            rollback_on_failure: true,
            rollback_finalizers: vec![Step::new("finalizer", "Finalizer", finalizer)],
        };
        let mut ctx = context();
        ctx.executor = StepExecutor::new(Box::new(FakeExecutor));
        let mut report = TestReport::default();
        assert!(!Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut report, &|| false));
        assert_eq!(
            report.calls,
            [
                (
                    "step".into(),
                    vec![
                        "outer".into(),
                        "outer".into(),
                        "after".into(),
                        "after".into()
                    ]
                ),
                ("undo step".into(), vec!["undo".into()]),
                (
                    "undo finalizer".into(),
                    vec!["outer".into(), "after".into()]
                ),
            ]
        );
    }

    impl Executor for FakeExecutor {
        fn run(&mut self, argv: &[OsString], _is_root: bool) -> io::Result<CommandOutput> {
            if argv.is_empty() {
                return Err(io::Error::other("launch failed"));
            }
            Ok(CommandOutput {
                return_code: Some(0),
                stdout: vec![0xff],
                stderr: vec![0xfe],
                call_id: None,
            })
        }

        fn authenticate(&mut self) -> io::Result<bool> {
            Ok(true)
        }
    }

    #[test]
    fn step_executor_records_distinct_calls_statuses_and_errors() {
        let mut executor = StepExecutor::new(Box::new(FakeExecutor));
        let args = vec![
            OsString::from("program"),
            OsString::from("a b"),
            OsString::from_vec(vec![0xff]),
        ];
        let first = executor.run(&args, true).unwrap();
        let second = executor.run(&args, false).unwrap();
        executor.set_command_status(&first, Status::MissingOk);
        assert_eq!(second.stdout, [0xff]);
        assert_eq!(second.stderr, [0xfe]);
        assert!(executor.authenticate().unwrap());
        assert!(executor.run(&[], false).is_err());
        let calls = executor.take_calls();
        assert_eq!(
            calls[0].argv,
            [vec!["sudo".into(), "-n".into(), "--".into()], args.clone()].concat()
        );
        assert_eq!(calls[0].status, Status::MissingOk);
        assert_eq!(calls[1].status, Status::Ok);
        assert_eq!(
            calls[2].argv,
            [OsString::from("sudo"), OsString::from("-v")]
        );
        assert_eq!(calls[3].error.as_deref(), Some("launch failed"));
    }

    #[test]
    fn process_executor_preserves_argument_and_output_bytes() {
        let mut executor = ProcessExecutor;
        let args = vec![
            OsString::from("sh"),
            OsString::from("-c"),
            OsString::from("printf '%s' \"$1\"; printf '\\377' >&2"),
            OsString::from("test"),
            OsString::from_vec(vec![b'a', b' ', 0xff]),
        ];
        let output = executor.run(&args, false).unwrap();
        assert_eq!(output.return_code, Some(0));
        assert_eq!(output.stdout, [b'a', b' ', 0xff]);
        assert_eq!(output.stderr, [0xff]);
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        assert!(
            executor
                .run(&[fixture.path().join("missing").into_os_string()], false)
                .is_err()
        );
        let failed = executor
            .run(&["sh".into(), "-c".into(), "exit 7".into()], false)
            .unwrap();
        assert_eq!(failed.return_code, Some(7));
    }

    #[test]
    fn process_executor_passes_sudo_arguments_and_authenticates_separately() {
        const CHILD_ENV: &str = "ERGO_INSTALLER_SUDO_TEST_CHILD";
        if std::env::var_os(CHILD_ENV).is_some() {
            let mut executor = ProcessExecutor;
            let output = executor
                .run(&["program".into(), "a b".into()], true)
                .unwrap();
            assert_eq!(output.stdout, b"-n\n--\nprogram\na b\n");
            assert!(executor.authenticate().unwrap());
            return;
        }
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let sudo = fixture.path().join("sudo");
        let log = fixture.path().join("calls");
        std::fs::write(
            &sudo,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$ERGO_SUDO_TEST_LOG\"\nprintf '%s\\n' \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&sudo, std::fs::Permissions::from_mode(0o755)).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "installer::framework::tests::process_executor_passes_sudo_arguments_and_authenticates_separately"])
            .env(CHILD_ENV, "1")
            .env("ERGO_SUDO_TEST_LOG", &log)
            .env("PATH", fixture.path())
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(log).unwrap(),
            "-n\n--\nprogram\na b\n-v\n"
        );
    }

    struct RecordedAction {
        name: &'static str,
        events: Rc<RefCell<Vec<String>>>,
        is_apply_error: bool,
        is_undo_error: bool,
        is_interrupted: Rc<Cell<bool>>,
        interrupts: bool,
    }

    impl ActionLogic for RecordedAction {
        fn dry_run(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            unreachable!()
        }

        fn apply_impl(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            self.events
                .borrow_mut()
                .push(format!("apply {}", self.name));
            if self.interrupts {
                self.is_interrupted.set(true);
            }
            if self.is_apply_error {
                return Err(io::Error::other("apply failed"));
            }
            Ok(Outcome {
                status: Status::Ok,
                message: None,
            })
        }

        fn undo(&mut self, _ctx: &mut Context) -> io::Result<Vec<Outcome>> {
            self.events.borrow_mut().push(format!("undo {}", self.name));
            if self.is_undo_error {
                return Err(io::Error::other("undo failed"));
            }
            Ok(vec![Outcome {
                status: Status::Ok,
                message: None,
            }])
        }
    }

    fn recorded_step(
        name: &'static str,
        events: &Rc<RefCell<Vec<String>>>,
        interrupted: &Rc<Cell<bool>>,
        apply_error: bool,
        undo_error: bool,
        interrupts: bool,
    ) -> Step {
        Step::new(
            name,
            name,
            Action::new(Box::new(RecordedAction {
                name,
                events: Rc::clone(events),
                is_apply_error: apply_error,
                is_undo_error: undo_error,
                is_interrupted: Rc::clone(interrupted),
                interrupts,
            })),
        )
    }

    #[derive(Default)]
    struct TestReport {
        statuses: Vec<Status>,
        is_success: Option<bool>,
        undo_statuses: Vec<(String, Status)>,
        calls: Vec<(String, Vec<OsString>)>,
    }

    impl Report for TestReport {
        fn step(&mut self, _step: &Step, outcome: &Outcome) {
            self.statuses.push(outcome.status);
        }

        fn undo(&mut self, step: &Step, outcome: &Outcome) {
            self.undo_statuses.push((step.id.clone(), outcome.status));
        }

        fn finish(&mut self, is_success: bool) {
            self.is_success = Some(is_success);
        }

        fn step_calls(&mut self, step: &Step, calls: &[CommandCall]) {
            self.calls.push((
                step.id.clone(),
                calls.iter().map(|call| call.argv[0].clone()).collect(),
            ));
        }

        fn undo_calls(&mut self, step: &Step, calls: &[CommandCall]) {
            self.calls.push((
                format!("undo {}", step.id),
                calls.iter().map(|call| call.argv[0].clone()).collect(),
            ));
        }
    }

    struct ReturnStatus(Status);

    struct ModeAction;

    impl ActionLogic for ModeAction {
        fn dry_run(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            panic!("dependent action must not run in dry run")
        }

        fn apply_impl(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            Ok(Outcome {
                status: Status::Ok,
                message: None,
            })
        }
    }

    impl ActionReadOnly for ReturnStatus {
        fn check(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            Ok(Outcome {
                status: self.0,
                message: None,
            })
        }
    }

    fn status_step(status: Status) -> Step {
        Step::new("test", "Test", Action::new(Box::new(ReturnStatus(status))))
    }

    struct TestExecutor;

    impl Executor for TestExecutor {
        fn run(&mut self, _argv: &[OsString], _is_root: bool) -> io::Result<CommandOutput> {
            unreachable!()
        }

        fn authenticate(&mut self) -> io::Result<bool> {
            unreachable!()
        }
    }

    struct Check {
        calls: usize,
        is_error: bool,
    }

    impl ActionReadOnly for Check {
        fn check(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
            self.calls += 1;
            if self.is_error {
                return Err(io::Error::other("check failed"));
            }
            Ok(Outcome {
                status: Status::Ok,
                message: Some(self.calls.to_string()),
            })
        }
    }

    fn context() -> Context {
        Context {
            executor: StepExecutor::new(Box::new(TestExecutor)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: "/tmp".into(),
            effective_uid: nix::unistd::geteuid().as_raw(),
        }
    }

    #[test]
    fn dry_run_and_apply_use_the_same_check() {
        let mut action = Action::new(Box::new(Check {
            calls: 0,
            is_error: false,
        }));
        let mut ctx = context();
        assert_eq!(
            action.dry_run(&mut ctx).unwrap().message.as_deref(),
            Some("1")
        );
        assert_eq!(
            action.apply(&mut ctx).unwrap().message.as_deref(),
            Some("2")
        );
    }

    #[test]
    #[should_panic(expected = "Action.apply() already called")]
    fn failed_apply_cannot_be_repeated() {
        let mut action = Action::new(Box::new(Check {
            calls: 0,
            is_error: true,
        }));
        let mut ctx = context();
        assert!(action.apply(&mut ctx).is_err());
        let _ = action.apply(&mut ctx);
    }

    #[test]
    fn dry_run_continues_after_error_and_skips_dependent_step() {
        let failed = Step::new(
            "error",
            "Error",
            Action::new(Box::new(Check {
                calls: 0,
                is_error: true,
            })),
        );
        let mut dependent = Step::new("dependent", "Dependent", Action::new(Box::new(ModeAction)));
        dependent.requires_prior_mutation = true;
        let mut plan = Plan {
            steps: vec![failed, dependent, status_step(Status::Ok)],
            ..Plan::default()
        };
        let mut report = TestReport::default();
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::DryRun,
            &mut report,
            &|| false
        ));
        assert_eq!(report.statuses, [Status::Failed, Status::Skip, Status::Ok]);
        assert_eq!(report.is_success, Some(false));
    }

    #[test]
    fn apply_stops_on_failure_but_continues_after_allowed_failure() {
        let mut allowed = status_step(Status::Failed);
        allowed.allow_failure = true;
        let mut plan = Plan {
            steps: vec![
                allowed,
                status_step(Status::Failed),
                status_step(Status::Ok),
            ],
            ..Plan::default()
        };
        let mut report = TestReport::default();
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut report,
            &|| { false }
        ));
        assert_eq!(report.statuses, [Status::Failed, Status::Failed]);
        assert_eq!(report.is_success, Some(false));
    }

    #[test]
    fn warning_does_not_fail_plan() {
        let mut plan = Plan {
            steps: vec![status_step(Status::Warning)],
            ..Plan::default()
        };
        let mut report = TestReport::default();
        assert!(Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut report,
            &|| { false }
        ));
        assert_eq!(report.statuses, [Status::Warning]);
        assert_eq!(report.is_success, Some(true));
    }

    #[test]
    fn allowed_failure_keeps_apply_unsuccessful_and_dependent_step_runs() {
        let mut allowed = status_step(Status::Failed);
        allowed.allow_failure = true;
        let mut dependent = Step::new("dependent", "Dependent", Action::new(Box::new(ModeAction)));
        dependent.requires_prior_mutation = true;
        let mut plan = Plan {
            steps: vec![allowed, dependent],
            ..Plan::default()
        };
        let mut report = TestReport::default();
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut report,
            &|| { false }
        ));
        assert_eq!(report.statuses, [Status::Failed, Status::Ok]);
        assert_eq!(report.is_success, Some(false));
    }

    #[test]
    fn rollback_includes_failed_step_continues_after_error_and_runs_finalizers_in_order() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(false));
        let mut plan = Plan {
            steps: vec![
                recorded_step("first", &events, &interrupted, false, false, false),
                recorded_step("second", &events, &interrupted, true, true, false),
            ],
            rollback_on_failure: true,
            rollback_finalizers: vec![
                recorded_step("finalizer1", &events, &interrupted, false, false, false),
                recorded_step("finalizer2", &events, &interrupted, false, false, false),
            ],
        };
        let mut report = TestReport::default();
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut report,
            &|| { interrupted.get() }
        ));
        assert_eq!(
            *events.borrow(),
            [
                "apply first",
                "apply second",
                "undo second",
                "undo first",
                "apply finalizer1",
                "apply finalizer2"
            ]
        );
        assert_eq!(
            report.undo_statuses,
            [
                ("second".into(), Status::Failed),
                ("first".into(), Status::Ok),
                ("finalizer1".into(), Status::Ok),
                ("finalizer2".into(), Status::Ok)
            ]
        );
    }

    #[test]
    fn no_finalizer_runs_when_undo_has_no_attempts() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(false));
        let failed = Step::new(
            "failed",
            "Failed",
            Action::new(Box::new(Check {
                calls: 0,
                is_error: true,
            })),
        );
        let mut plan = Plan {
            steps: vec![failed],
            rollback_on_failure: true,
            rollback_finalizers: vec![recorded_step(
                "finalizer",
                &events,
                &interrupted,
                false,
                false,
                false,
            )],
        };
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut TestReport::default(),
            &|| false
        ));
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn interruption_before_first_step_skips_rollback_finalizers() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(true));
        let mut plan = Plan {
            steps: vec![recorded_step(
                "first",
                &events,
                &interrupted,
                false,
                false,
                false,
            )],
            rollback_on_failure: true,
            rollback_finalizers: vec![recorded_step(
                "finalizer",
                &events,
                &interrupted,
                false,
                false,
                false,
            )],
        };
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut TestReport::default(),
            &|| interrupted.get()
        ));
        assert!(events.borrow().is_empty());
    }

    #[test]
    fn interruption_during_last_action_triggers_rollback() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let interrupted = Rc::new(Cell::new(false));
        let mut plan = Plan {
            steps: vec![recorded_step(
                "last",
                &events,
                &interrupted,
                false,
                false,
                true,
            )],
            rollback_on_failure: true,
            ..Plan::default()
        };
        assert!(!Runner::default().run(
            &mut plan,
            &mut context(),
            Mode::Apply,
            &mut TestReport::default(),
            &|| interrupted.get()
        ));
        assert_eq!(*events.borrow(), ["apply last", "undo last"]);
    }
}
