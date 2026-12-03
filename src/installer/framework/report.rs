use nix::libc;
use std::io::{IsTerminal, Write};
use std::os::fd::AsRawFd;
use unicode_width::UnicodeWidthStr;

use super::super::cli::Operation;
use super::super::scenario::Paths;
use super::{CommandCall, Mode, Outcome, Report, Status, Step, StepDetails};
use std::path::{Path, PathBuf};

pub struct ConsoleReport<'a> {
    pub mode: Mode,
    pub stdout: &'a mut dyn Write,
    pub stderr: &'a mut dyn Write,
    pub columns: Option<usize>,
    pub is_color: bool,
    needs_root: bool,
    has_rollback: bool,
    has_rollback_notice: bool,
    operation: Option<Operation>,
    paths: Option<Paths>,
    current_dir: Option<PathBuf>,
    kept_binary: bool,
    failures: Vec<String>,
    rollback_failures: Vec<String>,
}

impl<'a> ConsoleReport<'a> {
    pub fn for_stdout(
        mode: Mode,
        stdout: &'a mut std::io::Stdout,
        stderr: &'a mut dyn Write,
    ) -> Self {
        let is_terminal = stdout.is_terminal();
        let columns = is_terminal.then(|| terminal_width(stdout));
        let is_color = color_enabled(
            is_terminal,
            std::env::var_os("NO_COLOR").as_deref(),
            std::env::var_os("TERM").as_deref(),
        );
        Self::new(mode, stdout, stderr, columns, is_color)
    }
    pub fn new(
        mode: Mode,
        stdout: &'a mut dyn Write,
        stderr: &'a mut dyn Write,
        columns: Option<usize>,
        is_color: bool,
    ) -> Self {
        Self {
            mode,
            stdout,
            stderr,
            columns,
            is_color,
            needs_root: false,
            has_rollback: false,
            has_rollback_notice: false,
            operation: None,
            paths: None,
            current_dir: None,
            kept_binary: false,
            failures: Vec::new(),
            rollback_failures: Vec::new(),
        }
    }

    pub fn configure(&mut self, operation: Operation, paths: Paths, current_dir: Option<PathBuf>) {
        self.operation = Some(operation);
        self.paths = Some(paths);
        self.current_dir = current_dir;
    }

    pub fn startup_error(&mut self, error: &std::io::Error) {
        self.print_status("Start installer", Status::Failed);
        let _ = writeln!(self.stderr, "{error}");
    }

    fn label(status: Status) -> &'static str {
        match status {
            Status::Ok => "OK",
            Status::Checked => "CHECK OK",
            Status::MissingOk => "MISSING OK",
            Status::Skip => "SKIP",
            Status::NeedRoot => "SKIP, NEED ROOT",
            Status::Missing => "MISSING",
            Status::Warning => "WARNING",
            Status::Failed => "FAILED",
        }
    }

    fn format_status(&self, description: &str, status: Status, prefix: &str) -> String {
        let label = Self::label(status);
        let suffix_width = label.len() + 6;
        let gap = match self.columns {
            None => " ".to_owned(),
            Some(columns) => {
                let column = columns.saturating_sub(prefix.width() + suffix_width);
                let width = description.rsplit('\n').next().unwrap_or("").width();
                if width < column {
                    " ".repeat(column - width)
                } else {
                    format!("\n{prefix}{}", " ".repeat(column))
                }
            }
        };
        let label = if self.is_color {
            let color = match status {
                Status::Failed => 31,
                Status::NeedRoot | Status::Missing | Status::Warning => 33,
                _ => 32,
            };
            let reset = if prefix.is_empty() {
                "\x1b[0m"
            } else {
                "\x1b[39m"
            };
            format!("\x1b[{color}m{label}{reset}")
        } else {
            label.to_owned()
        };
        format!(
            "{prefix}{}{gap}... [{label}]",
            description.replace('\n', &format!("\n{prefix}"))
        )
    }

    fn print_status(&mut self, description: &str, status: Status) {
        let line = self.format_status(description, status, "");
        let _ = writeln!(self.stdout, "{line}");
    }

    fn print_commands(&mut self, calls: &[CommandCall], ghosts: &[CommandCall]) {
        if calls.is_empty() && ghosts.is_empty() {
            return;
        }
        let dim = if self.is_color { "\x1b[2m" } else { "" };
        let reset = if self.is_color { "\x1b[0m" } else { "" };
        let _ = writeln!(self.stdout, "{dim}┌─ Commands");
        for call in calls.iter().chain(ghosts) {
            let description = super::format_argv(&call.argv);
            let mut line = self.format_status(&description, call.status, "│ ");
            if self.is_color
                && call
                    .argv
                    .starts_with(&["sudo".into(), "-n".into(), "--".into()])
            {
                line = line.replacen("sudo -n --", "\x1b[38;5;172msudo -n --\x1b[39m", 1);
            }
            let _ = writeln!(self.stdout, "{line}");
            if let Some(output) = &call.output {
                let program = if call.argv.first().is_some_and(|v| v == "sudo") {
                    call.argv.get(3)
                } else {
                    call.argv.first()
                };
                if program.is_some_and(|v| {
                    v == "systemd-analyze" || v == "restorecon" || v == "matchpathcon"
                }) {
                    for (name, data) in [("stdout", &output.stdout), ("stderr", &output.stderr)] {
                        if !data.is_empty() {
                            let _ = writeln!(self.stdout, "│ {name}:");
                            for line in String::from_utf8_lossy(data).split_terminator('\n') {
                                if line.is_empty() {
                                    let _ = writeln!(self.stdout, "│");
                                } else {
                                    let _ = writeln!(self.stdout, "│   {line}");
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = writeln!(self.stdout, "└─{reset}");
    }

    fn manual_hint(&self, step: &Step) -> Option<String> {
        let paths = self.paths.as_ref()?;
        let session = paths.session.file_name()?.to_string_lossy();
        let system = paths.system.file_name()?.to_string_lossy();
        match step.id.as_str() {
            "check-session" => Some(
                "Use the XDG_CONFIG_HOME from the original installation, then retry uninstall."
                    .into(),
            ),
            "check-system" => Some(format!(
                "Inspect `systemctl --system cat {system}` and resolve the unit file before retrying uninstall."
            )),
            "owner" => Some(format!(
                "Inspect User= in {}; run uninstall from that account.",
                paths.system.display()
            )),
            "auth" => Some("Run `sudo -v` to authenticate, then retry uninstall.".into()),
            "disable" | "disabled" => Some(format!(
                "Run `systemctl --user disable {session}`, then retry uninstall."
            )),
            id if id == format!("stop-{session}") || id == format!("stopped-{session}") => {
                Some(format!(
                    "Run `systemctl --user stop {session}` and verify the service stopped, then retry uninstall."
                ))
            }
            id if id == format!("stop-{system}") || id == format!("stopped-{system}") => {
                Some(format!(
                    "Run `sudo -n -- systemctl --system stop {system}` and verify the service stopped, then retry uninstall."
                ))
            }
            "reload-user" => Some("Run `systemctl --user daemon-reload`.".into()),
            "reload-system" => Some("Run `sudo -n -- systemctl --system daemon-reload`.".into()),
            id if id.starts_with("remove-") => Some(format!(
                "Remove the file manually: {}.",
                step.title.trim_start_matches("Remove ")
            )),
            _ => None,
        }
    }
}

fn relative_path(path: &Path, base: &Path) -> PathBuf {
    let path_parts = path.components().collect::<Vec<_>>();
    let base_parts = base.components().collect::<Vec<_>>();
    let shared = path_parts
        .iter()
        .zip(&base_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = PathBuf::new();
    for _ in shared..base_parts.len() {
        result.push("..");
    }
    for part in &path_parts[shared..] {
        result.push(part.as_os_str());
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

fn color_enabled(
    is_terminal: bool,
    no_color: Option<&std::ffi::OsStr>,
    term: Option<&std::ffi::OsStr>,
) -> bool {
    is_terminal
        && no_color.is_none_or(|value| value.is_empty())
        && term.is_some_and(|value| !value.is_empty() && value != "dumb")
}

fn terminal_width(stdout: &std::io::Stdout) -> usize {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // TIOCGWINSZ writes the terminal size into `size`.
    if unsafe { libc::ioctl(stdout.as_raw_fd(), libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col > 0
    {
        usize::from(size.ws_col)
    } else {
        80
    }
}

impl Report for ConsoleReport<'_> {
    fn startup_error(&mut self, error: &std::io::Error) {
        ConsoleReport::startup_error(self, error);
    }
    fn step(&mut self, step: &Step, outcome: &Outcome) {
        self.needs_root |= outcome.status == Status::NeedRoot;
        self.kept_binary |= step.id == "keep-binary" && outcome.status == Status::Skip;
        if self.operation == Some(Operation::Uninstall) && self.mode == Mode::Apply {
            if outcome.status == Status::Failed && step.id.starts_with("remove-") {
                self.failures.push(format!(
                    "{}: {}",
                    step.title,
                    outcome.message.as_deref().unwrap_or("failed")
                ));
            }
            if matches!(outcome.status, Status::Failed | Status::Warning) {
                if let Some(hint) = self.manual_hint(step) {
                    let _ = writeln!(self.stderr, "{hint}");
                }
            }
        }
        self.print_status(&step.title, outcome.status);
        if matches!(outcome.status, Status::Failed | Status::Warning) {
            if let Some(message) = &outcome.message {
                let _ = writeln!(self.stderr, "{message}");
            }
        }
    }

    fn record_undo(&mut self, step: &Step, outcomes: &[Outcome]) {
        if !outcomes.is_empty() && !self.has_rollback_notice {
            self.has_rollback_notice = true;
            let _ = writeln!(self.stderr, "Rolling back...");
        }
        for outcome in outcomes
            .iter()
            .filter(|outcome| outcome.status == Status::Failed)
        {
            self.rollback_failures.push(format!(
                "{}: {}",
                step.title,
                outcome.message.as_deref().unwrap_or("failed")
            ));
        }
    }

    fn undo(&mut self, step: &Step, outcome: &Outcome) {
        let title = match &outcome.message {
            Some(message) => format!("Rollback: {} ({message})", step.title),
            None => format!("Rollback: {}", step.title),
        };
        self.print_status(&title, outcome.status);
    }

    fn verbose_step(&mut self, step: &Step, outcome: &Outcome, details: &StepDetails) {
        self.step(step, outcome);
        self.print_commands(&details.calls, &details.ghosts);
        if let Some(file) = &details.file {
            let dim = if self.is_color { "\x1b[2m" } else { "" };
            let reset = if self.is_color { "\x1b[0m" } else { "" };
            let _ = writeln!(self.stdout, "{dim}┌─ {}", file.path.display());
            for line in file.text.lines() {
                if line.is_empty() {
                    let _ = writeln!(self.stdout, "│");
                } else {
                    let _ = writeln!(self.stdout, "│ {line}");
                }
            }
            let _ = writeln!(self.stdout, "└─{reset}");
        }
    }

    fn verbose_undo(&mut self, step: &Step, outcomes: &[Outcome], calls: &[CommandCall]) {
        if !self.has_rollback {
            let _ = writeln!(self.stdout, "---ROLLBACK---");
            self.has_rollback = true;
        }
        if calls.is_empty() {
            for outcome in outcomes {
                self.undo(step, outcome);
            }
        } else {
            let _ = writeln!(self.stdout, "Rollback: {}", step.title);
            self.print_commands(calls, &[]);
            for outcome in outcomes {
                if matches!(outcome.status, Status::Failed | Status::Warning) {
                    if let Some(message) = &outcome.message {
                        let _ = writeln!(self.stderr, "{message}");
                    }
                }
            }
        }
    }

    fn finish(&mut self, is_success: bool) {
        if is_success && self.needs_root {
            let _ = writeln!(
                self.stdout,
                "Add --root to check paths that require elevated privileges."
            );
        }
        if !self.failures.is_empty() {
            let _ = writeln!(self.stderr, "\nUninstall failed:");
            for failure in &self.failures {
                let _ = writeln!(self.stderr, "  {failure}");
            }
        }
        if !self.rollback_failures.is_empty() {
            let _ = writeln!(self.stderr, "\nRollback actions that failed:");
            for failure in &self.rollback_failures {
                let _ = writeln!(self.stderr, "  {failure}");
            }
        }
        let message = match (self.mode, is_success, self.operation) {
            (Mode::DryRun, true, _) => "Dry run complete.",
            (Mode::DryRun, false, _) => "Dry run failed.",
            (Mode::Apply, true, Some(Operation::Install)) => {
                "Ergo Switcher started and autostart enabled."
            }
            (Mode::Apply, true, Some(Operation::Uninstall)) => "Uninstall complete.",
            (Mode::Apply, true, _) => "Operation complete.",
            (Mode::Apply, false, _) => "Operation failed.",
        };
        let _ = writeln!(self.stdout, "\n{message}");
        if is_success && self.mode == Mode::Apply && self.kept_binary {
            if let Some(paths) = &self.paths {
                let path = self.current_dir.as_deref().map_or_else(
                    || paths.binary.clone(),
                    |cwd| relative_path(&paths.binary, cwd),
                );
                let _ = writeln!(
                    self.stdout,
                    "You can now remove this binary: `{}`",
                    path.display()
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{
        Action, ActionLogic, Context, FileContent, Plan, ProcessExecutor, Runner, StepExecutor,
    };
    use std::ffi::OsString;
    use std::io;

    #[test]
    fn terminal_color_respects_environment() {
        use std::ffi::OsStr;
        let term = Some(OsStr::new("xterm"));
        assert!(color_enabled(true, None, term));
        assert!(color_enabled(true, Some(OsStr::new("")), term));
        assert!(!color_enabled(false, None, term));
        assert!(!color_enabled(true, Some(OsStr::new("1")), term));
        for value in [None, Some(OsStr::new("")), Some(OsStr::new("dumb"))] {
            assert!(!color_enabled(true, None, value));
        }
    }

    fn paths() -> Paths {
        Paths {
            binary: "/tmp/work/bin/app".into(),
            system: "/tmp/work/system.service".into(),
            session: "/tmp/work/session.service".into(),
            polkit: "/tmp/work/rule".into(),
        }
    }

    #[test]
    fn summary_includes_kept_binary_and_failure_lists() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        {
            let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, None, false);
            report.configure(Operation::Uninstall, paths(), Some("/tmp/work/sub".into()));
            let step = Step::new("keep-binary", "Keep", Action::new(Box::new(DetailAction)));
            report.step(
                &step,
                &Outcome {
                    status: Status::Skip,
                    message: None,
                },
            );
            report.finish(true);
        }
        let output = String::from_utf8(stdout).unwrap();
        assert!(
            output
                .contains("\n\nUninstall complete.\nYou can now remove this binary: `../bin/app`")
        );
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        {
            let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, None, false);
            report.configure(Operation::Uninstall, paths(), None);
            let step = Step::new(
                "remove-system",
                "Remove system",
                Action::new(Box::new(DetailAction)),
            );
            let failed = Outcome {
                status: Status::Failed,
                message: Some("denied".into()),
            };
            report.step(&step, &failed);
            report.record_undo(&step, &[failed]);
            report.finish(false);
        }
        let error = String::from_utf8(stderr).unwrap();
        assert!(error.contains("Remove the file manually"));
        assert!(error.contains("\n\nUninstall failed:\n  Remove system: denied"));
        assert!(error.contains("\n\nRollback actions that failed:\n  Remove system: denied"));
    }

    #[test]
    fn verbose_commands_include_tool_streams_next_to_call() {
        use crate::installer::framework::CommandOutput;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, None, false);
        let calls = ["systemd-analyze", "restorecon", "matchpathcon"].map(|program| CommandCall {
            argv: vec![program.into()],
            status: Status::Failed,
            output: Some(CommandOutput::new(
                Some(1),
                b"  one\n\ntwo\n".to_vec(),
                b"error\n".to_vec(),
            )),
            error: None,
        });
        report.print_commands(&calls, &[]);
        let text = String::from_utf8(stdout).unwrap();
        assert_eq!(
            text.matches("│ stdout:\n│     one\n│\n│   two\n│ stderr:\n│   error\n")
                .count(),
            3
        );
    }

    struct DetailAction;
    impl ActionLogic for DetailAction {
        fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
            use crate::installer::framework::Executor;
            ctx.executor
                .run(&["sh".into(), "-c".into(), "exit 0".into()], false)?;
            Ok(Outcome {
                status: Status::Failed,
                message: None,
            })
        }
        fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
            self.dry_run(ctx)
        }
        fn ghost_commands(&self, _ctx: &Context, _outcome: &Outcome) -> Vec<CommandCall> {
            vec![CommandCall::skipped(vec!["future".into()])]
        }
        fn file_content(&self, _ctx: &Context) -> Option<FileContent> {
            Some(FileContent {
                path: "/tmp/unit".into(),
                text: "a\n\nb\n".into(),
            })
        }
    }

    #[test]
    fn verbose_runner_displays_actual_and_planned_calls_and_file_on_failure() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut report = ConsoleReport::new(Mode::DryRun, &mut stdout, &mut stderr, None, false);
        let mut ctx = Context {
            executor: StepExecutor::new(Box::new(ProcessExecutor)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: "/tmp".into(),
            effective_uid: nix::unistd::geteuid().as_raw(),
        };
        let mut plan = Plan {
            steps: vec![Step::new(
                "detail",
                "Detail",
                Action::new(Box::new(DetailAction)),
            )],
            ..Plan::default()
        };
        assert!(!Runner { is_verbose: true }.run(
            &mut plan,
            &mut ctx,
            Mode::DryRun,
            &mut report,
            &|| false
        ));
        let output = String::from_utf8(stdout).unwrap();
        assert!(output.contains("Detail ... [FAILED]"));
        assert!(output.contains("┌─ Commands\n│ sh -c 'exit 0' ... [OK]\n│ future ... [SKIP]\n└─"));
        assert!(output.contains("┌─ /tmp/unit\n│ a\n│\n│ b\n└─"));
        assert!(!output.contains('\x1b'));
    }

    #[test]
    fn skipped_dependent_step_displays_planned_command() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut report = ConsoleReport::new(Mode::DryRun, &mut stdout, &mut stderr, None, false);
        let mut ctx = Context {
            executor: StepExecutor::new(Box::new(ProcessExecutor)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: "/tmp".into(),
            effective_uid: nix::unistd::geteuid().as_raw(),
        };
        let mut step = Step::new("detail", "Detail", Action::new(Box::new(DetailAction)));
        step.requires_prior_mutation = true;
        let mut plan = Plan {
            steps: vec![step],
            ..Plan::default()
        };
        assert!(Runner { is_verbose: true }.run(
            &mut plan,
            &mut ctx,
            Mode::DryRun,
            &mut report,
            &|| false
        ));
        let output = String::from_utf8(stdout).unwrap();
        assert!(output.contains("Detail ... [SKIP]"));
        assert!(output.contains("│ future ... [SKIP]"));
    }

    #[test]
    fn status_alignment_wrap_and_sudo_color() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, Some(20), true);
        assert_eq!(
            report.format_status("A", Status::Ok, ""),
            "A           ... [\x1b[32mOK\x1b[0m]"
        );
        assert!(
            report
                .format_status("a long description", Status::Failed, "")
                .contains("\n        ... [")
        );
        let call = CommandCall::skipped(vec![
            OsString::from("sudo"),
            "-n".into(),
            "--".into(),
            "tool".into(),
        ]);
        report.print_commands(&[call], &[]);
        assert!(
            String::from_utf8(stdout)
                .unwrap()
                .contains("\x1b[38;5;172msudo -n --\x1b[39m")
        );
    }

    #[test]
    fn verbose_rollback_separator_is_printed_once() {
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, None, false);
        let step = Step::new("test", "Test", Action::new(Box::new(DetailAction)));
        let outcome = Outcome {
            status: Status::Ok,
            message: None,
        };
        report.verbose_undo(&step, std::slice::from_ref(&outcome), &[]);
        report.verbose_undo(&step, &[outcome], &[]);
        assert_eq!(
            String::from_utf8(stdout)
                .unwrap()
                .matches("---ROLLBACK---")
                .count(),
            1
        );
    }
}
