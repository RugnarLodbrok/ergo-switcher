use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use super::InstallerState;
use crate::installer::framework::{
    ActionLogic, ActionReadOnly, CommandCall, CommandSpec, Context, Executor, Outcome, Privilege,
    Run, Status,
};

const MATCHPATHCON: &str = "matchpathcon";
const RESTORECON: &str = "restorecon";

pub struct CheckSelinux {
    pub path: PathBuf,
    pub state: Rc<RefCell<InstallerState>>,
}
fn tool_available(ctx: &mut Context, tool: &str, is_root: bool) -> io::Result<bool> {
    let argv = ["sh", "-c", "command -v \"$1\"", "sh", tool].map(OsString::from);
    let output = ctx.executor.run(&argv, is_root)?;
    if output.return_code == Some(0) {
        return Ok(true);
    }
    if output.return_code == Some(1) && output.stderr.is_empty() {
        ctx.executor.set_command_status(&output, Status::Missing);
        return Ok(false);
    }
    let detail = if !output.stderr.is_empty() {
        String::from_utf8_lossy(&output.stderr).trim().to_owned()
    } else if let Some(code) = output.return_code {
        format!("Command exited with status {code}")
    } else {
        "Command terminated without an exit code".into()
    };
    Err(io::Error::other(format!("Cannot locate {tool}: {detail}")))
}
fn outcome(status: Status, message: Option<String>) -> Outcome {
    Outcome { status, message }
}
impl ActionReadOnly for CheckSelinux {
    fn check(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        for (tool, is_root) in [(MATCHPATHCON, false), (RESTORECON, true)] {
            if is_root && !ctx.is_root_available {
                continue;
            }
            if !tool_available(ctx, tool, is_root)? {
                self.state.borrow_mut().selinux_tool_missing = Some(tool.into());
                return Ok(outcome(Status::Ok, None));
            }
        }
        let output = ctx.executor.run(
            &[
                MATCHPATHCON.into(),
                "--".into(),
                self.path.as_os_str().into(),
            ],
            false,
        )?;
        match output.return_code {
            None => Ok(outcome(
                Status::Failed,
                Some("matchpathcon terminated without an exit code".into()),
            )),
            Some(0) if !ctx.is_root_available => Ok(outcome(Status::NeedRoot, None)),
            Some(0) => {
                self.state.borrow_mut().is_selinux_available = true;
                Ok(outcome(Status::Ok, None))
            }
            Some(_) => Ok(outcome(Status::Ok, None)),
        }
    }
}

pub struct LabelSelinux {
    pub path: PathBuf,
    pub state: Rc<RefCell<InstallerState>>,
    pub is_verify: bool,
}
impl LabelSelinux {
    fn command(&self) -> Run {
        let argv = if self.is_verify {
            vec![
                MATCHPATHCON.into(),
                "-V".into(),
                "--".into(),
                self.path.as_os_str().into(),
            ]
        } else {
            vec![RESTORECON.into(), self.path.as_os_str().into()]
        };
        Run::new(
            CommandSpec {
                argv,
                mutates_system: !self.is_verify,
                expected_stdout: None,
            },
            if self.is_verify {
                Privilege::User
            } else {
                Privilege::Root
            },
            vec![],
        )
    }
    fn skipped(&self) -> Outcome {
        match &self.state.borrow().selinux_tool_missing {
            Some(tool) if !self.is_verify => outcome(
                Status::Warning,
                Some(format!("SELinux labeling skipped: {tool} not found")),
            ),
            _ => outcome(Status::Skip, None),
        }
    }
}
impl ActionLogic for LabelSelinux {
    fn dry_run(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(self.skipped())
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if !self.state.borrow().is_selinux_available {
            return Ok(self.skipped());
        }
        self.command().apply_impl(ctx)
    }
    fn ghost_commands(&self, ctx: &Context, _: &Outcome) -> Vec<CommandCall> {
        self.command()
            .ghost_commands(ctx, &outcome(Status::Skip, None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{CommandOutput, StepExecutor};
    use std::collections::VecDeque;

    struct Fake {
        outputs: VecDeque<CommandOutput>,
        calls: Rc<RefCell<Vec<(Vec<OsString>, bool)>>>,
    }
    impl Executor for Fake {
        fn run(&mut self, args: &[OsString], root: bool) -> io::Result<CommandOutput> {
            self.calls.borrow_mut().push((args.to_vec(), root));
            Ok(self.outputs.pop_front().unwrap())
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            unreachable!()
        }
    }
    fn context(codes: &[i32], root: bool) -> (Context, Rc<RefCell<Vec<(Vec<OsString>, bool)>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let outputs = codes
            .iter()
            .map(|code| CommandOutput::new(Some(*code), vec![], vec![]))
            .collect();
        let executor = Fake {
            outputs,
            calls: calls.clone(),
        };
        (
            Context {
                executor: StepExecutor::new(Box::new(executor)),
                is_root_requested: root,
                is_root_available: root,
                executable: None,
                temp_dir: "/tmp".into(),
                effective_uid: 1000,
            },
            calls,
        )
    }
    fn state() -> Rc<RefCell<InstallerState>> {
        Rc::new(RefCell::new(InstallerState {
            user: "user".into(),
            contents: None,
            selinux_tool_missing: None,
            is_selinux_available: false,
        }))
    }
    #[test]
    fn availability_handles_missing_tools_policy_and_root() {
        for (codes, root, status, missing, available) in [
            (&[1][..], true, Status::Ok, Some(MATCHPATHCON), false),
            (&[0, 1][..], true, Status::Ok, Some(RESTORECON), false),
            (&[0, 0, 1][..], true, Status::Ok, None, false),
            (&[0, 0][..], false, Status::NeedRoot, None, false),
            (&[0, 0, 0][..], true, Status::Ok, None, true),
        ] {
            let (mut ctx, _) = context(codes, root);
            let state = state();
            let mut action = CheckSelinux {
                path: "/tmp/bin".into(),
                state: state.clone(),
            };
            assert_eq!(action.check(&mut ctx).unwrap().status, status);
            assert_eq!(state.borrow().selinux_tool_missing.as_deref(), missing);
            assert_eq!(state.borrow().is_selinux_available, available);
        }
    }
    #[test]
    fn labeling_runs_restore_then_verify_and_propagates_failures() {
        let (mut ctx, calls) = context(&[0, 0], true);
        let state = state();
        state.borrow_mut().is_selinux_available = true;
        let mut label = LabelSelinux {
            path: "/tmp/bin".into(),
            state: state.clone(),
            is_verify: false,
        };
        let mut verify = LabelSelinux {
            path: "/tmp/bin".into(),
            state,
            is_verify: true,
        };
        assert_eq!(label.apply_impl(&mut ctx).unwrap().status, Status::Ok);
        assert_eq!(verify.apply_impl(&mut ctx).unwrap().status, Status::Ok);
        let calls = calls.borrow();
        assert_eq!(
            calls[0],
            (vec!["restorecon".into(), "/tmp/bin".into()], true)
        );
        assert_eq!(
            calls[1],
            (
                vec![
                    "matchpathcon".into(),
                    "-V".into(),
                    "--".into(),
                    "/tmp/bin".into()
                ],
                false
            )
        );
        drop(calls);
        let (mut ctx, _) = context(&[1], true);
        assert_eq!(verify.apply_impl(&mut ctx).unwrap().status, Status::Failed);
    }

    #[test]
    fn dry_run_plans_both_commands_even_when_tool_is_missing() {
        let (mut ctx, _) = context(&[], false);
        let state = state();
        state.borrow_mut().selinux_tool_missing = Some(MATCHPATHCON.into());
        for is_verify in [false, true] {
            let mut action = LabelSelinux {
                path: "/tmp/bin".into(),
                state: state.clone(),
                is_verify,
            };
            let result = action.dry_run(&mut ctx).unwrap();
            assert_eq!(
                result.status,
                if is_verify {
                    Status::Skip
                } else {
                    Status::Warning
                }
            );
            let calls = action.ghost_commands(&ctx, &result);
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].status, Status::Skip);
            assert_eq!(
                calls[0].argv[if is_verify { 0 } else { 3 }],
                if is_verify { MATCHPATHCON } else { RESTORECON }
            );
        }
    }

    #[test]
    fn missing_tool_is_reported_on_command() {
        use crate::installer::framework::{Action, Mode, Plan, Report, Runner, Step};
        #[derive(Default)]
        struct Capture(Vec<Status>);
        impl Report for Capture {
            fn step(&mut self, _: &Step, _: &Outcome) {}
            fn undo(&mut self, _: &Step, _: &Outcome) {}
            fn finish(&mut self, _: bool) {}
            fn step_calls(&mut self, _: &Step, calls: &[CommandCall]) {
                self.0.extend(calls.iter().map(|call| call.status));
            }
        }
        let (mut ctx, _) = context(&[1], false);
        let mut plan = Plan {
            steps: vec![Step::new(
                "selinux",
                "SELinux",
                Action::new(Box::new(CheckSelinux {
                    path: "/tmp/bin".into(),
                    state: state(),
                })),
            )],
            ..Plan::default()
        };
        let mut report = Capture::default();
        assert!(Runner::default().run(&mut plan, &mut ctx, Mode::DryRun, &mut report, &|| false));
        assert_eq!(report.0, vec![Status::Missing]);
    }
}
