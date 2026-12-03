use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::installer::framework::{
    ActionLogic, ActionReadOnly, CommandCall, CommandSpec, Context, Executor, Outcome, Privilege,
    Run, Status,
};

const PROPERTIES: &str = "--property=LoadState,ActiveState,UnitFileState,FragmentPath";

#[derive(Clone, Copy)]
pub enum Manager {
    User,
    System,
}

impl Manager {
    fn argument(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }
    pub fn command(self, args: Vec<OsString>, is_mutation: bool) -> Run {
        let mut argv = vec!["systemctl".into(), self.argument().into()];
        argv.extend(args);
        let privilege = if is_mutation && matches!(self, Self::System) {
            Privilege::Root
        } else {
            Privilege::User
        };
        Run::new(
            CommandSpec {
                argv,
                mutates_system: is_mutation,
                expected_stdout: None,
            },
            privilege,
            vec![],
        )
    }
}

#[derive(Clone)]
pub struct Unit {
    pub name: OsString,
    pub manager: Manager,
}
impl Unit {
    pub fn command(&self, verb: &str, is_mutation: bool) -> Run {
        self.manager
            .command(vec![verb.into(), self.name.clone()], is_mutation)
    }
    pub fn show_argv(&self) -> Vec<OsString> {
        vec![
            "systemctl".into(),
            self.manager.argument().into(),
            "show".into(),
            "--all".into(),
            PROPERTIES.into(),
            self.name.clone(),
        ]
    }
}

#[derive(Debug)]
pub struct UnitState {
    pub load: Vec<u8>,
    pub active: Vec<u8>,
    pub unit_file_state: Vec<u8>,
    pub fragment_path: Option<PathBuf>,
}
impl UnitState {
    pub fn is_missing(&self) -> bool {
        self.load == b"not-found" && self.fragment_path.is_none()
    }
    pub fn is_disabled(&self) -> bool {
        self.unit_file_state == b"disabled"
            || self.unit_file_state == b"static"
            || (self.is_missing() && self.unit_file_state.is_empty())
    }
}

fn parse_state(stdout: &[u8]) -> Option<UnitState> {
    let mut fields: [Option<&[u8]>; 4] = [None; 4];
    let names: [&[u8]; 4] = [
        b"LoadState",
        b"ActiveState",
        b"UnitFileState",
        b"FragmentPath",
    ];
    for line in stdout
        .strip_suffix(b"\n")
        .unwrap_or(stdout)
        .split(|b| *b == b'\n')
    {
        let at = line.iter().position(|b| *b == b'=')?;
        let index = names.iter().position(|name| *name == &line[..at])?;
        if fields[index].replace(&line[at + 1..]).is_some() {
            return None;
        }
    }
    let [Some(load), Some(active), Some(file), Some(fragment)] = fields else {
        return None;
    };
    if load.is_empty() || active.is_empty() {
        return None;
    }
    Some(UnitState {
        load: load.into(),
        active: active.into(),
        unit_file_state: file.into(),
        fragment_path: (!fragment.is_empty())
            .then(|| PathBuf::from(OsString::from_vec(fragment.into()))),
    })
}

pub fn read_unit(
    ctx: &mut Context,
    unit: &Unit,
    is_missing_allowed: bool,
) -> io::Result<UnitState> {
    let output = ctx.executor.run(&unit.show_argv(), false)?;
    let state = parse_state(&output.stdout);
    if let Some(state) = state {
        let accepted = output.return_code == Some(0)
            || (state.is_missing()
                && matches!(output.return_code, Some(1 | 4))
                && output.stderr.is_empty());
        if accepted {
            if state.is_missing() {
                ctx.executor.set_command_status(
                    &output,
                    if is_missing_allowed {
                        Status::MissingOk
                    } else {
                        Status::Missing
                    },
                );
            }
            return Ok(state);
        }
    }
    ctx.executor.set_command_status(&output, Status::Failed);
    let detail = if output.return_code == Some(0) {
        "ambiguous or incomplete unit state".to_owned()
    } else if !output.stderr.is_empty() {
        String::from_utf8_lossy(&output.stderr).trim().to_owned()
    } else {
        format!("command exited with status {:?}", output.return_code)
    };
    Err(io::Error::other(format!(
        "Cannot read {}: {detail}",
        unit.name.to_string_lossy()
    )))
}

pub struct CheckUnitFree {
    pub unit: Unit,
}
impl ActionReadOnly for CheckUnitFree {
    fn check(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let state = read_unit(ctx, &self.unit, true)?;
        if state.is_missing() && state.active == b"inactive" && state.unit_file_state.is_empty() {
            Ok(Outcome {
                status: Status::Ok,
                message: None,
            })
        } else {
            Ok(Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "systemd already knows {}: {state:?}",
                    self.unit.name.to_string_lossy()
                )),
            })
        }
    }
}

pub struct CheckUnitFile {
    pub unit: Unit,
    pub path: PathBuf,
    pub is_install: bool,
}
fn same_file(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.metadata(), b.metadata()) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}
impl CheckUnitFile {
    fn check(&self, ctx: &mut Context) -> io::Result<Outcome> {
        let state = read_unit(ctx, &self.unit, !self.is_install)?;
        if !self.is_install && state.is_missing() {
            return Ok(Outcome {
                status: Status::Ok,
                message: None,
            });
        }
        if (!self.is_install || state.load == b"loaded")
            && state
                .fragment_path
                .as_ref()
                .is_some_and(|p| same_file(p, &self.path))
        {
            return Ok(Outcome {
                status: Status::Ok,
                message: None,
            });
        }
        Ok(Outcome {
            status: Status::Failed,
            message: Some(format!(
                "Expected {}, systemd reports {:?} ({})",
                self.path.display(),
                state.fragment_path,
                String::from_utf8_lossy(&state.load)
            )),
        })
    }
}
impl ActionLogic for CheckUnitFile {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if self.is_install {
            Ok(Outcome {
                status: Status::Skip,
                message: None,
            })
        } else {
            self.check(ctx)
        }
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx)
    }
    fn ghost_commands(&self, _ctx: &Context, _outcome: &Outcome) -> Vec<CommandCall> {
        if self.is_install {
            vec![CommandCall::skipped(self.unit.show_argv())]
        } else {
            vec![]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{CommandOutput, StepExecutor};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Fake {
        output: CommandOutput,
        calls: Rc<RefCell<Vec<(Vec<OsString>, bool)>>>,
    }
    impl Executor for Fake {
        fn run(&mut self, args: &[OsString], is_root: bool) -> io::Result<CommandOutput> {
            self.calls.borrow_mut().push((args.to_vec(), is_root));
            Ok(self.output.clone())
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            unreachable!()
        }
    }
    fn context(
        code: i32,
        stdout: &[u8],
        stderr: &[u8],
    ) -> (Context, Rc<RefCell<Vec<(Vec<OsString>, bool)>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let fake = Fake {
            output: CommandOutput::new(Some(code), stdout.to_vec(), stderr.to_vec()),
            calls: calls.clone(),
        };
        (
            Context {
                executor: StepExecutor::new(Box::new(fake)),
                is_root_requested: false,
                is_root_available: false,
                executable: None,
                temp_dir: "/tmp".into(),
                effective_uid: 1000,
            },
            calls,
        )
    }
    fn unit(manager: Manager) -> Unit {
        Unit {
            name: "example.service".into(),
            manager,
        }
    }
    const MISSING: &[u8] =
        b"LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\n";
    const LOADED: &[u8] =
        b"LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=/tmp/example\n";

    #[test]
    fn managers_build_commands_with_expected_privilege() {
        for (manager, arg, root) in [
            (Manager::User, "--user", false),
            (Manager::System, "--system", true),
        ] {
            let run = unit(manager).command("stop", true);
            assert_eq!(
                run.command.argv,
                vec![
                    OsString::from("systemctl"),
                    arg.into(),
                    "stop".into(),
                    "example.service".into()
                ]
            );
            assert!(run.command.mutates_system);
            assert!(matches!(
                (run.privilege, root),
                (Privilege::Root, true) | (Privilege::User, false)
            ));
            assert!(matches!(
                unit(manager).command("status", false).privilege,
                Privilege::User
            ));
        }
    }

    #[test]
    fn accepts_missing_response_codes_and_rejects_bad_protocol() {
        for code in [0, 1, 4] {
            let (mut ctx, calls) = context(code, MISSING, b"");
            assert!(
                read_unit(&mut ctx, &unit(Manager::User), true)
                    .unwrap()
                    .is_missing()
            );
            assert_eq!(calls.borrow()[0], (unit(Manager::User).show_argv(), false));
        }
        for code in [1, 4, 5] {
            let (mut ctx, _) = context(code, LOADED, b"");
            assert!(read_unit(&mut ctx, &unit(Manager::System), false).is_err());
        }
        let (mut ctx, _) = context(1, MISSING, b"error");
        assert!(read_unit(&mut ctx, &unit(Manager::System), false).is_err());
        for bad in [b"LoadState=loaded\nActiveState=active\n".as_slice(), b"LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath=/tmp/a\nExtra=x\n", b"LoadState=loaded\nLoadState=loaded\nActiveState=active\nUnitFileState=\nFragmentPath=\n", b"LoadState=\nActiveState=active\nUnitFileState=\nFragmentPath=\n"] {
            let (mut ctx, _) = context(0, bad, b"");
            assert!(read_unit(&mut ctx, &unit(Manager::User), true).is_err());
        }
    }

    #[test]
    fn checks_free_and_loaded_fragment() {
        let (mut ctx, _) = context(0, MISSING, b"");
        assert_eq!(
            CheckUnitFree {
                unit: unit(Manager::User)
            }
            .check(&mut ctx)
            .unwrap()
            .status,
            Status::Ok
        );
        let (mut ctx, _) = context(0, LOADED, b"");
        assert_eq!(
            CheckUnitFree {
                unit: unit(Manager::User)
            }
            .check(&mut ctx)
            .unwrap()
            .status,
            Status::Failed
        );
        let mut check = CheckUnitFile {
            unit: unit(Manager::System),
            path: "/tmp/example".into(),
            is_install: true,
        };
        assert_eq!(check.dry_run(&mut ctx).unwrap().status, Status::Skip);
        assert_eq!(check.apply_impl(&mut ctx).unwrap().status, Status::Ok);
        check.path = "/tmp/other".into();
        assert_eq!(check.apply_impl(&mut ctx).unwrap().status, Status::Failed);
        check.is_install = false;
        assert_eq!(check.dry_run(&mut ctx).unwrap().status, Status::Failed);
        let (mut missing, _) = context(4, MISSING, b"");
        assert_eq!(check.dry_run(&mut missing).unwrap().status, Status::Ok);
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let first = root.path().join("first");
        let second = root.path().join("second");
        std::fs::write(&first, "unit").unwrap();
        std::fs::hard_link(&first, &second).unwrap();
        assert!(same_file(&first, &second));
    }

    #[test]
    fn command_status_distinguishes_missing_and_invalid_responses() {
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
        for (code, response, is_install, expected) in [
            (4, MISSING, false, Status::MissingOk),
            (4, MISSING, true, Status::Missing),
            (
                0,
                b"LoadState=loaded\nActiveState=\nUnitFileState=\nFragmentPath=\n".as_slice(),
                false,
                Status::Failed,
            ),
        ] {
            let (mut ctx, _) = context(code, response, b"");
            let action = CheckUnitFile {
                unit: unit(Manager::User),
                path: "/tmp/unit".into(),
                is_install,
            };
            let mut plan = Plan {
                steps: vec![Step::new("unit", "Unit", Action::new(Box::new(action)))],
                ..Plan::default()
            };
            let mut report = Capture::default();
            Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut report, &|| false);
            assert_eq!(report.0, vec![expected]);
        }
    }

    #[test]
    fn failed_read_still_plans_disable_and_stop() {
        let (mut ctx, _) = context(0, b"invalid", b"");
        let mut disable = DisableAutostart {
            unit: unit(Manager::User),
        };
        assert!(disable.dry_run(&mut ctx).is_err());
        let failed = Outcome {
            status: Status::Failed,
            message: None,
        };
        assert_eq!(disable.ghost_commands(&ctx, &failed)[0].argv[2], "disable");
        let mut stop = StopUnit {
            unit: unit(Manager::System),
        };
        assert!(stop.dry_run(&mut ctx).is_err());
        assert_eq!(stop.ghost_commands(&ctx, &failed)[0].argv[5], "stop");
    }
}

pub struct EnableAutostart {
    pub unit: Unit,
    undo: Vec<crate::installer::framework::Action>,
}
impl EnableAutostart {
    pub fn new(unit: Unit) -> Self {
        Self { unit, undo: vec![] }
    }
}
impl ActionLogic for EnableAutostart {
    fn dry_run(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(Outcome {
            status: Status::Skip,
            message: None,
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.undo
            .push(crate::installer::framework::Action::new(Box::new(
                self.unit.command("disable", true),
            )));
        self.unit.command("enable", true).apply_impl(ctx)
    }
    fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        Ok(self
            .undo
            .iter_mut()
            .rev()
            .map(|action| {
                action.apply(ctx).unwrap_or_else(|e| Outcome {
                    status: Status::Failed,
                    message: Some(e.to_string()),
                })
            })
            .collect())
    }
    fn ghost_commands(&self, ctx: &Context, outcome: &Outcome) -> Vec<CommandCall> {
        self.unit
            .command("enable", true)
            .ghost_commands(ctx, outcome)
    }
}

pub struct StartSwitcherSession {
    pub session: Unit,
    pub system: Unit,
    undo: Vec<crate::installer::framework::Action>,
}
impl StartSwitcherSession {
    pub fn new(session: Unit, system: Unit) -> Self {
        Self {
            session,
            system,
            undo: vec![],
        }
    }
}
impl ActionLogic for StartSwitcherSession {
    fn dry_run(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(Outcome {
            status: Status::Skip,
            message: None,
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.undo
            .push(crate::installer::framework::Action::new(Box::new(
                self.system.command("stop", true),
            )));
        self.undo
            .push(crate::installer::framework::Action::new(Box::new(
                self.session.command("stop", true),
            )));
        self.session.command("start", true).apply_impl(ctx)
    }
    fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        Ok(self
            .undo
            .iter_mut()
            .rev()
            .map(|action| {
                action.apply(ctx).unwrap_or_else(|e| Outcome {
                    status: Status::Failed,
                    message: Some(e.to_string()),
                })
            })
            .collect())
    }
    fn ghost_commands(&self, ctx: &Context, outcome: &Outcome) -> Vec<CommandCall> {
        self.session
            .command("start", true)
            .ghost_commands(ctx, outcome)
    }
}

pub struct DisableAutostart {
    pub unit: Unit,
}
impl ActionLogic for DisableAutostart {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx).map(|result| {
            result.unwrap_or(Outcome {
                status: Status::Skip,
                message: None,
            })
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if let Some(result) = self.check(ctx)? {
            return Ok(result);
        }
        self.unit.command("disable", true).apply_impl(ctx)
    }
    fn ghost_commands(&self, ctx: &Context, _: &Outcome) -> Vec<CommandCall> {
        self.unit.command("disable", true).ghost_commands(
            ctx,
            &Outcome {
                status: Status::Skip,
                message: None,
            },
        )
    }
}
impl DisableAutostart {
    fn check(&self, ctx: &mut Context) -> io::Result<Option<Outcome>> {
        let state = read_unit(ctx, &self.unit, true)?;
        Ok(state.is_disabled().then(|| Outcome {
            status: if state.is_missing() {
                Status::Ok
            } else {
                Status::Skip
            },
            message: None,
        }))
    }
}

pub struct ConfirmAutostartDisabled {
    pub unit: Unit,
}
impl ActionLogic for ConfirmAutostartDisabled {
    fn dry_run(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(Outcome {
            status: Status::Skip,
            message: None,
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let state = read_unit(ctx, &self.unit, true)?;
        Ok(if state.is_disabled() {
            Outcome {
                status: Status::Ok,
                message: None,
            }
        } else {
            Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "Autostart not disabled for {}: {}",
                    self.unit.name.to_string_lossy(),
                    String::from_utf8_lossy(&state.unit_file_state)
                )),
            }
        })
    }
    fn ghost_commands(&self, _: &Context, _: &Outcome) -> Vec<CommandCall> {
        vec![CommandCall::skipped(self.unit.show_argv())]
    }
}

pub struct StopUnit {
    pub unit: Unit,
}
impl ActionLogic for StopUnit {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let state = read_unit(ctx, &self.unit, true)?;
        Ok(Outcome {
            status: if state.is_missing() {
                Status::Ok
            } else {
                Status::Skip
            },
            message: None,
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        if read_unit(ctx, &self.unit, true)?.is_missing() {
            return Ok(Outcome {
                status: Status::Ok,
                message: None,
            });
        }
        let mut outcome = self.unit.command("stop", true).apply_impl(ctx)?;
        if outcome.status == Status::Failed {
            outcome.status = Status::Warning;
        }
        Ok(outcome)
    }
    fn ghost_commands(&self, ctx: &Context, _: &Outcome) -> Vec<CommandCall> {
        self.unit.command("stop", true).ghost_commands(
            ctx,
            &Outcome {
                status: Status::Skip,
                message: None,
            },
        )
    }
}

pub struct ConfirmUnitStopped {
    pub unit: Unit,
}
impl ActionLogic for ConfirmUnitStopped {
    fn dry_run(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(Outcome {
            status: Status::Skip,
            message: None,
        })
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let state = read_unit(ctx, &self.unit, true)?;
        Ok(
            if state.active == b"inactive" || state.active == b"failed" {
                Outcome {
                    status: Status::Ok,
                    message: None,
                }
            } else {
                Outcome {
                    status: Status::Failed,
                    message: Some(format!(
                        "Stopping {} was not confirmed: {}",
                        self.unit.name.to_string_lossy(),
                        String::from_utf8_lossy(&state.active)
                    )),
                }
            },
        )
    }
    fn ghost_commands(&self, _: &Context, _: &Outcome) -> Vec<CommandCall> {
        vec![CommandCall::skipped(self.unit.show_argv())]
    }
}
