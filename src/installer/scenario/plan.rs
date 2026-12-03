use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::selinux::{CheckSelinux, LabelSelinux};
use super::systemd::{
    CheckUnitFile, CheckUnitFree, ConfirmAutostartDisabled, ConfirmUnitStopped, DisableAutostart,
    EnableAutostart, Manager, StartSwitcherSession, StopUnit, Unit,
};
use super::{CheckOwner, InstallerState, Paths, PrepareUnitContents};
use crate::installer::framework::files::{Change, CheckDestination, File, Source};
use crate::installer::framework::{
    Action, ActionReadOnly, Authenticate, CommandSpec, Context, Outcome, Plan, Privilege, Run,
    Status, Step,
};

pub const SERVICE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const QDBUS_NAMES: [&str; 3] = ["qdbus-qt6", "qdbus6", "qdbus"];

pub struct Environment {
    pub runtime: Option<OsString>,
    pub bus: Option<OsString>,
    pub session_type: Option<OsString>,
    pub current_desktop: Option<OsString>,
    pub service_path: Vec<PathBuf>,
}

impl Environment {
    pub fn from_process() -> Self {
        Self {
            runtime: std::env::var_os("XDG_RUNTIME_DIR"),
            bus: std::env::var_os("DBUS_SESSION_BUS_ADDRESS"),
            session_type: std::env::var_os("XDG_SESSION_TYPE"),
            current_desktop: std::env::var_os("XDG_CURRENT_DESKTOP"),
            service_path: std::env::split_paths(SERVICE_PATH).collect(),
        }
    }
}

struct CheckDesktop {
    session_type: Option<OsString>,
    desktop: Option<OsString>,
}
impl ActionReadOnly for CheckDesktop {
    fn check(&mut self, _: &mut Context) -> io::Result<Outcome> {
        let is_wayland = self.session_type.as_deref() == Some("wayland".as_ref());
        let is_kde = self
            .desktop
            .as_ref()
            .is_some_and(|s| s.to_string_lossy().split(':').any(|part| part == "KDE"));
        Ok(if is_wayland && is_kde {
            outcome(Status::Ok, None)
        } else {
            outcome(
                Status::Failed,
                Some("An active KDE Wayland session is required".into()),
            )
        })
    }
}

struct FindQdbus {
    path: Vec<PathBuf>,
}
fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        && nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_ok()
}
impl ActionReadOnly for FindQdbus {
    fn check(&mut self, _: &mut Context) -> io::Result<Outcome> {
        let found = QDBUS_NAMES
            .iter()
            .any(|name| self.path.iter().any(|dir| executable(&dir.join(name))));
        Ok(if found {
            outcome(Status::Ok, None)
        } else {
            outcome(
                Status::Failed,
                Some(format!("Cannot find qdbus in {SERVICE_PATH}")),
            )
        })
    }
}
fn outcome(status: Status, message: Option<String>) -> Outcome {
    Outcome { status, message }
}
fn step(
    id: &str,
    title: &str,
    action: impl crate::installer::framework::ActionLogic + 'static,
) -> Step {
    Step::new(id, title, Action::new(Box::new(action)))
}
fn destination(path: &Path, privilege: Privilege) -> Step {
    let id = format!("check-{}", path.display());
    let title = format!("Check that the destination is free: {}", path.display());
    step(
        &id,
        &title,
        CheckDestination {
            path: path.into(),
            privilege,
        },
    )
}

pub fn install_plan(paths: &Paths, state: Rc<RefCell<InstallerState>>, env: Environment) -> Plan {
    let session = Unit {
        name: paths.session.file_name().unwrap_or_default().into(),
        manager: Manager::User,
    };
    let system = Unit {
        name: paths.system.file_name().unwrap_or_default().into(),
        manager: Manager::System,
    };
    let mut steps = vec![
        step(
            "contents",
            "Check XDG_RUNTIME_DIR and prepare unit files",
            PrepareUnitContents {
                state: state.clone(),
                runtime: env.runtime,
                bus: env.bus,
            },
        ),
        step(
            "desktop",
            "Check for an active KDE Wayland session",
            CheckDesktop {
                session_type: env.session_type,
                desktop: env.current_desktop,
            },
        ),
    ];
    for target in ["graphical-session.target", "plasma-workspace.target"] {
        let run = Manager::User.command(
            vec!["is-active".into(), "--quiet".into(), target.into()],
            false,
        );
        steps.push(step(target, &format!("Check that {target} is active"), run));
    }
    steps.push(step(
        "qdbus",
        "Find qdbus in the service PATH",
        FindQdbus {
            path: env.service_path,
        },
    ));
    for unit in [session.clone(), system.clone()] {
        let name = unit.name.to_string_lossy();
        let id = format!("free-{name}");
        let title = format!("Check that {name} is free");
        steps.push(step(&id, &title, CheckUnitFree { unit }));
    }
    steps.push(destination(&paths.session, Privilege::User));
    steps.push(step("auth", "Authenticate with sudo", Authenticate));
    for path in [&paths.binary, &paths.system, &paths.polkit] {
        steps.push(destination(path, Privilege::Root));
    }
    steps.push(step(
        "selinux",
        "Check SELinux labeling availability",
        CheckSelinux {
            path: paths.binary.clone(),
            state: state.clone(),
        },
    ));
    for (path, privilege, mode, kind) in [
        (&paths.binary, Privilege::Root, 0o755, 0),
        (&paths.system, Privilege::Root, 0o644, 1),
        (&paths.session, Privilege::User, 0o644, 2),
        (&paths.polkit, Privilege::Root, 0o644, 3),
    ] {
        let state = state.clone();
        let source = if kind == 0 {
            Source::RunningExecutable
        } else {
            Source::Prepared(Box::new(move |_| {
                let state = state.borrow();
                let contents = state
                    .contents
                    .as_ref()
                    .ok_or_else(|| io::Error::other("Unit contents are not prepared"))?;
                Ok(match kind {
                    1 => &contents.system,
                    2 => &contents.session,
                    _ => &contents.polkit,
                }
                .clone())
            }))
        };
        let id = format!("create-{}", path.display());
        let title = format!("Create {}", path.display());
        steps.push(step(
            &id,
            &title,
            File::new(
                Change::Create {
                    path: path.clone(),
                    source,
                    mode,
                },
                privilege,
            ),
        ));
    }
    steps.push(step(
        "label",
        "Apply SELinux label",
        LabelSelinux {
            path: paths.binary.clone(),
            state: state.clone(),
            is_verify: false,
        },
    ));
    steps.push(step(
        "verify-label",
        "Verify SELinux label",
        LabelSelinux {
            path: paths.binary.clone(),
            state,
            is_verify: true,
        },
    ));
    for (id, argv) in [
        (
            "verify-system",
            vec![
                OsString::from("systemd-analyze"),
                "verify".into(),
                paths.system.as_os_str().into(),
            ],
        ),
        (
            "verify-session",
            vec![
                OsString::from("systemd-analyze"),
                "--user".into(),
                "verify".into(),
                paths.session.as_os_str().into(),
            ],
        ),
    ] {
        let run = Run::new(
            CommandSpec {
                argv,
                mutates_system: false,
                expected_stdout: None,
            },
            Privilege::User,
            vec![],
        );
        let name = if id == "verify-system" {
            &system.name
        } else {
            &session.name
        };
        let mut item = step(id, &format!("Verify {}", name.to_string_lossy()), run);
        item.requires_prior_mutation = true;
        steps.push(item);
    }
    for manager in [Manager::System, Manager::User] {
        steps.push(reload_step(manager));
    }
    for (id, unit, path) in [
        ("check-session", session.clone(), &paths.session),
        ("check-system", system.clone(), &paths.system),
    ] {
        let title = format!("Check loaded unit file {}", unit.name.to_string_lossy());
        steps.push(step(
            id,
            &title,
            CheckUnitFile {
                unit,
                path: path.clone(),
                is_install: true,
            },
        ));
    }
    steps.push(step(
        "enable",
        &format!("Enable {}", session.name.to_string_lossy()),
        EnableAutostart::new(session.clone()),
    ));
    let mut enabled = Manager::User.command(vec!["is-enabled".into(), session.name.clone()], false);
    enabled.command.expected_stdout = Some("enabled".into());
    let mut item = step(
        "enabled",
        &format!("Confirm autostart for {}", session.name.to_string_lossy()),
        enabled,
    );
    item.requires_prior_mutation = true;
    steps.push(item);
    steps.push(step(
        "start",
        &format!("Start {}", session.name.to_string_lossy()),
        StartSwitcherSession::new(session.clone(), system.clone()),
    ));
    for unit in [session, system] {
        let id = format!("active-{}", unit.name.to_string_lossy());
        let title = format!("Confirm {} is active", unit.name.to_string_lossy());
        let mut item = step(&id, &title, unit.command("is-active", false));
        item.requires_prior_mutation = true;
        steps.push(item);
    }
    Plan {
        steps,
        rollback_on_failure: true,
        rollback_finalizers: vec![reload_step(Manager::User), reload_step(Manager::System)],
    }
}

fn reload_step(manager: Manager) -> Step {
    let id = match manager {
        Manager::User => "reload-user",
        Manager::System => "reload-system",
    };
    let title = match manager {
        Manager::User => "Reload systemd (user)",
        Manager::System => "Reload systemd (system)",
    };
    step(
        id,
        title,
        manager.command(vec!["daemon-reload".into()], true),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{
        CommandOutput, Executor, Mode, Report, Runner, StepExecutor,
    };

    #[derive(Default)]
    struct Fake {
        calls: Rc<RefCell<Vec<String>>>,
    }
    impl Executor for Fake {
        fn run(&mut self, args: &[OsString], _: bool) -> io::Result<CommandOutput> {
            let command = args
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            self.calls.borrow_mut().push(command);
            let is_show = args.iter().any(|arg| arg == "show");
            let is_path = args.first().is_some_and(|arg| arg == "sh");
            let stdout = if is_show {
                b"LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\n"
                    .to_vec()
            } else {
                vec![]
            };
            Ok(CommandOutput::new(
                Some(if is_path { 3 } else { 0 }),
                stdout,
                vec![],
            ))
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            self.calls.borrow_mut().push("auth".into());
            Ok(true)
        }
    }
    #[derive(Default)]
    struct Capture {
        steps: Vec<(String, Status)>,
    }
    impl Report for Capture {
        fn step(&mut self, step: &Step, outcome: &Outcome) {
            self.steps.push((step.id.clone(), outcome.status));
        }
        fn undo(&mut self, _: &Step, _: &Outcome) {}
        fn finish(&mut self, _: bool) {}
    }
    fn fixture(root: &Path) -> (Paths, Rc<RefCell<InstallerState>>, Environment) {
        std::fs::write(root.join("qdbus"), "").unwrap();
        std::fs::set_permissions(root.join("qdbus"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let paths = Paths {
            binary: root.join("bin"),
            system: root.join("system.service"),
            session: root.join("session.service"),
            polkit: root.join("polkit"),
        };
        let state = Rc::new(RefCell::new(InstallerState {
            user: "user".into(),
            contents: None,
            selinux_tool_missing: None,
            is_selinux_available: false,
        }));
        let env = Environment {
            runtime: Some(root.into()),
            bus: None,
            session_type: Some("wayland".into()),
            current_desktop: Some("KDE".into()),
            service_path: vec![root.into()],
        };
        (paths, state, env)
    }
    fn run(plan: &mut Plan, mode: Mode) -> (bool, Capture, Rc<RefCell<Vec<String>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let fake = Fake {
            calls: calls.clone(),
        };
        let mut ctx = Context {
            executor: StepExecutor::new(Box::new(fake)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: "/tmp".into(),
            effective_uid: 1000,
        };
        let mut report = Capture::default();
        let ok = Runner::default().run(plan, &mut ctx, mode, &mut report, &|| false);
        (ok, report, calls)
    }
    #[test]
    fn initial_plan_orders_checks_and_shares_prepared_contents() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let (paths, state, env) = fixture(root.path());
        let mut plan = install_plan(&paths, state.clone(), env);
        plan.steps.truncate(12);
        let (ok, report, calls) = run(&mut plan, Mode::Apply);
        assert!(ok);
        let ids = report
            .steps
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &ids[..9],
            &[
                "contents",
                "desktop",
                "graphical-session.target",
                "plasma-workspace.target",
                "qdbus",
                "free-session.service",
                "free-system.service",
                &format!("check-{}", paths.session.display()),
                "auth"
            ]
        );
        assert_eq!(ids.len(), 12);
        assert_eq!(
            &ids[9..],
            &[
                format!("check-{}", paths.binary.display()),
                format!("check-{}", paths.system.display()),
                format!("check-{}", paths.polkit.display())
            ]
        );
        assert!(state.borrow().contents.is_some());
        assert_eq!(
            &calls.borrow()[..2],
            &[
                "systemctl --user is-active --quiet graphical-session.target",
                "systemctl --user is-active --quiet plasma-workspace.target"
            ]
        );
        assert_eq!(
            calls
                .borrow()
                .iter()
                .filter(|v| v.as_str() == "auth")
                .count(),
            1
        );
    }
    #[test]
    fn failure_stops_apply_and_dry_run_continues() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let (paths, state, mut env) = fixture(root.path());
        env.session_type = Some("x11".into());
        let mut plan = install_plan(&paths, state, env);
        plan.steps.truncate(12);
        let (ok, report, calls) = run(&mut plan, Mode::Apply);
        assert!(!ok);
        assert_eq!(report.steps.len(), 2);
        assert!(calls.borrow().is_empty());
        let (paths, state, mut env) = fixture(root.path());
        env.session_type = Some("x11".into());
        let mut plan = install_plan(&paths, state, env);
        plan.steps.truncate(12);
        let (ok, report, calls) = run(&mut plan, Mode::DryRun);
        assert!(!ok);
        assert_eq!(report.steps.len(), 12);
        assert!(
            calls
                .borrow()
                .iter()
                .any(|v| v.contains("systemctl --user show"))
        );
        assert!(!calls.borrow().iter().any(|v| v == "auth"));
    }

    #[test]
    fn qdbus_requires_a_supported_executable_in_service_path() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let calls = Rc::new(RefCell::new(Vec::new()));
        let mut ctx = Context {
            executor: StepExecutor::new(Box::new(Fake { calls })),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: root.path().into(),
            effective_uid: 1000,
        };
        let mut action = FindQdbus {
            path: vec![root.path().into()],
        };
        assert_eq!(action.check(&mut ctx).unwrap().status, Status::Failed);
        for name in QDBUS_NAMES {
            let path = root.path().join(name);
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(action.check(&mut ctx).unwrap().status, Status::Failed);
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(action.check(&mut ctx).unwrap().status, Status::Ok);
            std::fs::remove_file(path).unwrap();
        }
    }
}

#[cfg(test)]
mod component_tests {
    use super::*;
    use crate::installer::framework::{
        CommandOutput, Executor, Mode, ProcessExecutor, Report, Runner, StepExecutor,
    };

    struct Fake {
        fail: &'static str,
        calls: Rc<RefCell<Vec<String>>>,
        root: PathBuf,
    }
    impl Executor for Fake {
        fn run(&mut self, args: &[OsString], _: bool) -> io::Result<CommandOutput> {
            let command = args[0].to_string_lossy().to_string();
            let display = if command == "systemctl" || command == "systemd-analyze" {
                args.iter()
                    .map(|arg| arg.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                command.clone()
            };
            self.calls.borrow_mut().push(display);
            if command == "sh" && args.get(2).is_some_and(|arg| arg == "command -v \"$1\"") {
                return Ok(CommandOutput::new(Some(0), vec![], vec![]));
            }
            if command == "systemctl" {
                let output = if args.iter().any(|arg| arg == "show") {
                    if self
                        .calls
                        .borrow()
                        .iter()
                        .any(|call| call.contains("daemon-reload"))
                    {
                        let scope = if args[1] == "--user" {
                            "session"
                        } else {
                            "system"
                        };
                        format!("LoadState=loaded\nActiveState=active\nUnitFileState=enabled\nFragmentPath={}\n", self.root.join(scope).join("unit").display()).into_bytes()
                    } else {
                        b"LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\n".to_vec()
                    }
                } else if args.iter().any(|arg| arg == "is-enabled") {
                    b"enabled\n".to_vec()
                } else {
                    vec![]
                };
                let failed = args.iter().any(|arg| arg == self.fail) && !self.fail.is_empty();
                return Ok(CommandOutput::new(Some(i32::from(failed)), output, vec![]));
            }
            if command == "systemd-analyze" {
                return Ok(CommandOutput::new(Some(0), vec![], vec![]));
            }
            if command == "install" {
                let src = Path::new(&args[args.len() - 2]);
                let dst = Path::new(&args[args.len() - 1]);
                std::fs::create_dir_all(dst.parent().unwrap())?;
                std::fs::copy(src, dst)?;
                let mode = u32::from_str_radix(&args[4].to_string_lossy(), 8).unwrap();
                std::fs::set_permissions(dst, std::fs::Permissions::from_mode(mode))?;
                return Ok(CommandOutput::new(Some(0), vec![], vec![]));
            }
            if command == "rm" {
                std::fs::remove_file(Path::new(args.last().unwrap()))?;
                return Ok(CommandOutput::new(Some(0), vec![], vec![]));
            }
            if command == "restorecon" || command == "matchpathcon" {
                let is_verify = args.iter().any(|arg| arg == "-V");
                let fails = command == self.fail && (command != "matchpathcon" || is_verify);
                return Ok(CommandOutput::new(Some(i32::from(fails)), vec![], vec![]));
            }
            ProcessExecutor.run(args, false)
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            Ok(true)
        }
    }
    #[derive(Default)]
    struct Quiet(Vec<String>);
    impl Report for Quiet {
        fn step(&mut self, step: &Step, _: &Outcome) {
            self.0.push(step.id.clone());
        }
        fn undo(&mut self, _: &Step, _: &Outcome) {}
        fn finish(&mut self, _: bool) {}
    }
    #[test]
    fn labeling_failure_rolls_back_created_components() {
        for fail in ["restorecon", "matchpathcon", ""] {
            let root = tempfile::Builder::new()
                .prefix("installer fixture ")
                .tempdir_in("/tmp")
                .unwrap();
            let path = root.path();
            std::fs::write(path.join("qdbus"), "").unwrap();
            std::fs::set_permissions(path.join("qdbus"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let source = path.join("source");
            std::fs::write(&source, "binary").unwrap();
            let paths = Paths {
                binary: path.join("bin/app"),
                system: path.join("system/unit"),
                session: path.join("session/unit"),
                polkit: path.join("polkit/rule"),
            };
            let state = Rc::new(RefCell::new(InstallerState {
                user: "user".into(),
                contents: None,
                selinux_tool_missing: None,
                is_selinux_available: false,
            }));
            let env = Environment {
                runtime: Some(path.into()),
                bus: None,
                session_type: Some("wayland".into()),
                current_desktop: Some("KDE".into()),
                service_path: vec![path.into()],
            };
            let mut plan = install_plan(&paths, state.clone(), env);
            plan.steps.truncate(19);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let executor = Fake {
                fail,
                calls: calls.clone(),
                root: path.into(),
            };
            let mut ctx = Context {
                executor: StepExecutor::new(Box::new(executor)),
                is_root_requested: false,
                is_root_available: false,
                executable: Some(std::fs::File::open(source).unwrap()),
                temp_dir: path.into(),
                effective_uid: 1000,
            };
            let mut report = Quiet::default();
            let success =
                Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut report, &|| false);
            assert_eq!(success, fail.is_empty());
            if fail.is_empty() {
                let expected_ids = [&paths.binary, &paths.system, &paths.session, &paths.polkit]
                    .map(|path| format!("create-{}", path.display()));
                assert_eq!(&report.0[13..17], &expected_ids);
                let state = state.borrow();
                let contents = state.contents.as_ref().unwrap();
                for (path, expected, mode) in [
                    (&paths.binary, "binary", 0o755),
                    (&paths.system, contents.system.as_str(), 0o644),
                    (&paths.session, contents.session.as_str(), 0o644),
                    (&paths.polkit, contents.polkit.as_str(), 0o644),
                ] {
                    assert_eq!(std::fs::read_to_string(path).unwrap(), expected);
                    assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, mode);
                }
                continue;
            }
            for path in [&paths.binary, &paths.system, &paths.session, &paths.polkit] {
                assert!(!path.exists());
            }
            let calls = calls.borrow();
            assert_eq!(calls.iter().filter(|call| *call == "install").count(), 4);
            assert_eq!(calls.iter().filter(|call| *call == "rm").count(), 4);
            assert!(calls.iter().any(|call| call == fail));
        }
    }

    #[test]
    fn full_install_and_partial_start_failures() {
        for fail in ["", "enable", "start"] {
            let root = tempfile::Builder::new()
                .prefix("installer fixture ")
                .tempdir_in("/tmp")
                .unwrap();
            let path = root.path();
            std::fs::write(path.join("qdbus"), "").unwrap();
            std::fs::set_permissions(path.join("qdbus"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            let source = path.join("source");
            std::fs::write(&source, "binary").unwrap();
            let paths = Paths {
                binary: path.join("bin/app"),
                system: path.join("system/unit"),
                session: path.join("session/unit"),
                polkit: path.join("polkit/rule"),
            };
            let state = Rc::new(RefCell::new(InstallerState {
                user: "user".into(),
                contents: None,
                selinux_tool_missing: None,
                is_selinux_available: false,
            }));
            let env = Environment {
                runtime: Some(path.into()),
                bus: None,
                session_type: Some("wayland".into()),
                current_desktop: Some("KDE".into()),
                service_path: vec![path.into()],
            };
            let mut plan = install_plan(&paths, state, env);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let executor = Fake {
                fail,
                calls: calls.clone(),
                root: path.into(),
            };
            let mut ctx = Context {
                executor: StepExecutor::new(Box::new(executor)),
                is_root_requested: false,
                is_root_available: false,
                executable: Some(std::fs::File::open(source).unwrap()),
                temp_dir: path.into(),
                effective_uid: 1000,
            };
            let success = Runner::default().run(
                &mut plan,
                &mut ctx,
                Mode::Apply,
                &mut Quiet::default(),
                &|| false,
            );
            assert_eq!(success, fail.is_empty());
            let calls = calls.borrow();
            let select = |needle: &str| calls.iter().position(|v| v.contains(needle)).unwrap();
            assert!(select("systemd-analyze verify") < select("systemd-analyze --user verify"));
            assert!(
                select("systemd-analyze --user verify")
                    < select("systemctl --system daemon-reload")
            );
            assert!(
                select("systemctl --system daemon-reload")
                    < select("systemctl --user daemon-reload")
            );
            let user_show = calls
                .iter()
                .rposition(|v| v.contains("systemctl --user show"))
                .unwrap();
            let system_show = calls
                .iter()
                .rposition(|v| v.contains("systemctl --system show"))
                .unwrap();
            assert!(select("systemctl --user daemon-reload") < user_show);
            assert!(user_show < system_show);
            assert!(system_show < select("systemctl --user enable"));
            assert!(
                fail.is_empty()
                    || select("systemctl --user enable") < select("systemctl --user disable")
            );
            if fail == "start" {
                assert!(select("systemctl --user start") < select("systemctl --user stop"));
                assert!(select("systemctl --user stop") < select("systemctl --system stop"));
                assert!(select("systemctl --system stop") < select("systemctl --user disable"));
            }
            if !fail.is_empty() {
                assert!(!paths.binary.exists());
                let disable = select("systemctl --user disable");
                let removals = calls
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| *v == "rm")
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>();
                assert_eq!(removals.len(), 4);
                assert!(disable < removals[0]);
                assert!(
                    removals[3]
                        < calls
                            .iter()
                            .rposition(|v| v == "systemctl --user daemon-reload")
                            .unwrap()
                );
                assert!(
                    calls
                        .iter()
                        .rposition(|v| v == "systemctl --user daemon-reload")
                        .unwrap()
                        < calls
                            .iter()
                            .rposition(|v| v == "systemctl --system daemon-reload")
                            .unwrap()
                );
            } else {
                assert!(select("systemctl --user enable") < select("systemctl --user start"));
                assert!(select("systemctl --user enable") < select("systemctl --user is-enabled"));
                assert!(select("systemctl --user is-enabled") < select("systemctl --user start"));
                assert!(
                    select("systemctl --user start") < select("systemctl --user is-active unit")
                );
                assert!(
                    select("systemctl --user is-active unit")
                        < select("systemctl --system is-active")
                );
                assert!(select("systemctl --user start") < select("systemctl --system is-active"));
            }
        }
    }
}

struct KeepInstalledBinary;
impl ActionReadOnly for KeepInstalledBinary {
    fn check(&mut self, _: &mut Context) -> io::Result<Outcome> {
        Ok(outcome(Status::Skip, None))
    }
}

fn file_digest(file: &mut std::fs::File) -> io::Result<ring::digest::Digest> {
    use std::io::{Read, Seek};
    file.rewind()?;
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(digest.finish())
}

pub fn remove_binary_step(path: &Path, source: io::Result<&mut std::fs::File>) -> io::Result<Step> {
    use std::os::unix::fs::MetadataExt;
    let installed_error = |error: io::Error| {
        io::Error::other(format!(
            "Could not read the installed binary `{}` ({error}).\nRemove this file manually, then rerun `uninstall`.",
            path.display()
        ))
    };
    let source_error = |error: io::Error| {
        io::Error::other(format!(
            "Could not read the running binary `/proc/self/exe` ({error}).\nRun `{} uninstall` to remove the installation.",
            path.display()
        ))
    };
    let remove = || {
        let mut result = step(
            "remove-binary",
            &format!("Remove {}", path.display()),
            File::new(Change::Remove { path: path.into() }, Privilege::Root),
        );
        result.allow_failure = true;
        result
    };
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(remove()),
        Err(error) => return Err(installed_error(error)),
        Ok(_) => {}
    }
    if !std::fs::metadata(path).map_err(&installed_error)?.is_file() {
        return Err(installed_error(io::Error::other("not a regular file")));
    }
    let mut installed = std::fs::File::open(path).map_err(&installed_error)?;
    let metadata = installed.metadata().map_err(&installed_error)?;
    if !metadata.is_file() {
        return Err(installed_error(io::Error::other("not a regular file")));
    }
    let source = source.map_err(&source_error)?;
    let running = source.metadata().map_err(&source_error)?;
    if !running.is_file() {
        return Err(source_error(io::Error::other("not a regular file")));
    }
    if running.dev() == metadata.dev() && running.ino() == metadata.ino() {
        return Ok(step(
            "keep-binary",
            &format!("Keep the installed executable {}", path.display()),
            KeepInstalledBinary,
        ));
    }
    if file_digest(source).map_err(&source_error)?.as_ref()
        != file_digest(&mut installed)
            .map_err(&installed_error)?
            .as_ref()
    {
        return Err(io::Error::other(format!(
            "This binary differs from the installed one.\nRun `{} uninstall` to remove the installation.",
            path.display()
        )));
    }
    Ok(remove())
}

#[cfg(test)]
mod binary_tests {
    use super::*;
    #[test]
    fn selects_removal_or_keep_and_rejects_bad_sources() {
        let root = tempfile::Builder::new()
            .prefix("binary fixture ")
            .tempdir_in("/tmp")
            .unwrap();
        let installed = root.path().join("installed");
        assert_eq!(
            remove_binary_step(&installed, Err(io::Error::other("source unavailable")))
                .unwrap()
                .id,
            "remove-binary"
        );
        std::fs::write(&installed, b"binary").unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&installed, &link).unwrap();
        let mut source = std::fs::File::open(&link).unwrap();
        assert_eq!(
            remove_binary_step(&installed, Ok(&mut source)).unwrap().id,
            "keep-binary"
        );
        let copy = root.path().join("copy");
        std::fs::write(&copy, b"binary").unwrap();
        let mut source = std::fs::File::open(&copy).unwrap();
        assert_eq!(
            remove_binary_step(&installed, Ok(&mut source)).unwrap().id,
            "remove-binary"
        );
        std::fs::write(&copy, b"other").unwrap();
        let mismatch = remove_binary_step(&installed, Ok(&mut source))
            .err()
            .unwrap()
            .to_string();
        assert!(mismatch.contains("This binary differs from the installed one."));
        assert!(mismatch.contains(&format!("{} uninstall", installed.display())));
        let error = remove_binary_step(&installed, Err(io::Error::other("source unavailable")))
            .err()
            .unwrap();
        assert!(error.to_string().contains("source unavailable"));
        let invalid = remove_binary_step(root.path(), Ok(&mut source))
            .err()
            .unwrap()
            .to_string();
        assert!(invalid.contains("Could not read the installed binary"));
        assert!(invalid.contains("Remove this file manually"));
        let mut unreadable = std::fs::File::create(root.path().join("write-only")).unwrap();
        let error = remove_binary_step(&installed, Ok(&mut unreadable))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("Could not read the running binary"));
    }

    #[test]
    fn uninstall_plan_rejects_binary_before_any_step_or_authentication() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let paths = Paths {
            binary: root.path().join("bin"),
            system: root.path().join("system"),
            session: root.path().join("session"),
            polkit: root.path().join("polkit"),
        };
        std::fs::write(&paths.binary, "installed").unwrap();
        let state = Rc::new(RefCell::new(InstallerState {
            user: "user".into(),
            contents: None,
            selinux_tool_missing: None,
            is_selinux_available: false,
        }));
        assert!(uninstall_plan(&paths, state, Err(io::Error::other("source error"))).is_err());
        assert_eq!(std::fs::read_to_string(&paths.binary).unwrap(), "installed");
    }
}

pub fn uninstall_plan(
    paths: &Paths,
    state: Rc<RefCell<InstallerState>>,
    source: io::Result<&mut std::fs::File>,
) -> io::Result<Plan> {
    let binary = remove_binary_step(&paths.binary, source)?;
    let session = Unit {
        name: paths.session.file_name().unwrap_or_default().into(),
        manager: Manager::User,
    };
    let system = Unit {
        name: paths.system.file_name().unwrap_or_default().into(),
        manager: Manager::System,
    };
    let mut steps = vec![
        step(
            "check-session",
            "Check loaded session unit",
            CheckUnitFile {
                unit: session.clone(),
                path: paths.session.clone(),
                is_install: false,
            },
        ),
        step(
            "check-system",
            "Check loaded system unit",
            CheckUnitFile {
                unit: system.clone(),
                path: paths.system.clone(),
                is_install: false,
            },
        ),
        step("auth", "Authenticate with sudo", Authenticate),
        step(
            "owner",
            "Check installed unit owner",
            CheckOwner {
                path: paths.system.clone(),
                state,
            },
        ),
        step(
            "disable",
            "Disable autostart",
            DisableAutostart {
                unit: session.clone(),
            },
        ),
        step(
            "disabled",
            "Confirm autostart is disabled",
            ConfirmAutostartDisabled {
                unit: session.clone(),
            },
        ),
    ];
    for unit in [session.clone(), system.clone()] {
        let title = format!("Stop {}", unit.name.to_string_lossy());
        steps.push(step(
            &format!("stop-{}", unit.name.to_string_lossy()),
            &title,
            StopUnit { unit },
        ));
    }
    for unit in [session, system] {
        let title = format!("Confirm {} is stopped", unit.name.to_string_lossy());
        steps.push(step(
            &format!("stopped-{}", unit.name.to_string_lossy()),
            &title,
            ConfirmUnitStopped { unit },
        ));
    }
    for (id, path, privilege) in [
        ("remove-session", &paths.session, Privilege::User),
        ("remove-system", &paths.system, Privilege::Root),
        ("remove-polkit", &paths.polkit, Privilege::Root),
    ] {
        let mut item = step(
            id,
            &format!("Remove {}", path.display()),
            File::new(Change::Remove { path: path.clone() }, privilege),
        );
        item.allow_failure = true;
        steps.push(item);
    }
    steps.push(binary);
    for manager in [Manager::System, Manager::User] {
        let mut item = reload_step(manager);
        item.allow_failure = true;
        steps.push(item);
    }
    Ok(Plan {
        steps,
        rollback_on_failure: false,
        rollback_finalizers: vec![],
    })
}

#[cfg(test)]
mod uninstall_tests {
    use super::*;
    use crate::installer::framework::{
        CommandOutput, Executor, Mode, ProcessExecutor, Report, Runner, StepExecutor,
    };

    struct Fake {
        paths: Paths,
        failure: &'static str,
        disabled: bool,
        stopped_user: bool,
        stopped_system: bool,
        calls: Rc<RefCell<Vec<String>>>,
    }
    impl Executor for Fake {
        fn run(&mut self, args: &[OsString], _: bool) -> io::Result<CommandOutput> {
            let command = args[0].to_string_lossy().to_string();
            let display = args
                .iter()
                .map(|arg| arg.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" ");
            self.calls.borrow_mut().push(display);
            if command == "sh" && args.get(2).is_some_and(|arg| arg == "command -v \"$1\"") {
                return Ok(CommandOutput::new(Some(1), vec![], vec![]));
            }
            if command == "rm"
                && self.failure == "remove"
                && args.last() == Some(&self.paths.system.clone().into_os_string())
            {
                return Ok(CommandOutput::new(
                    Some(1),
                    vec![],
                    b"remove failed".to_vec(),
                ));
            }
            if command != "systemctl" {
                return ProcessExecutor.run(args, false);
            }
            let is_user = args[1] == "--user";
            if args.iter().any(|arg| arg == "show") {
                let stopped = if is_user {
                    self.stopped_user
                } else {
                    self.stopped_system
                };
                let active = if stopped { "inactive" } else { "active" };
                let enabled = if self.disabled { "disabled" } else { "enabled" };
                let path = if self.failure == "foreign" && is_user {
                    self.paths.binary.clone()
                } else if is_user {
                    self.paths.session.clone()
                } else {
                    self.paths.system.clone()
                };
                return Ok(CommandOutput::new(Some(0), format!("LoadState=loaded\nActiveState={active}\nUnitFileState={enabled}\nFragmentPath={}\n", path.display()).into_bytes(), vec![]));
            }
            if args.iter().any(|arg| arg == "disable") {
                if self.failure == "disable" {
                    return Ok(CommandOutput::new(Some(1), vec![], vec![]));
                }
                if self.failure != "confirm-disabled" {
                    self.disabled = true;
                }
            }
            if args.iter().any(|arg| arg == "stop") {
                if self.failure != "confirm-stopped" && (self.failure != "system-active" || is_user)
                {
                    if is_user {
                        self.stopped_user = true;
                    } else {
                        self.stopped_system = true;
                    }
                }
                if self.failure == "stop" {
                    return Ok(CommandOutput::new(Some(1), vec![], vec![]));
                }
            }
            if self.failure == "reload" && !is_user && args.iter().any(|arg| arg == "daemon-reload")
            {
                return Ok(CommandOutput::new(
                    Some(1),
                    vec![],
                    b"reload failed".to_vec(),
                ));
            }
            Ok(CommandOutput::new(Some(0), vec![], vec![]))
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            self.calls.borrow_mut().push("auth".into());
            Ok(self.failure != "auth-denied")
        }
    }
    #[derive(Default)]
    struct Capture(Vec<(String, Status)>);
    impl Report for Capture {
        fn step(&mut self, step: &Step, outcome: &Outcome) {
            self.0.push((step.id.clone(), outcome.status));
        }
        fn undo(&mut self, _: &Step, _: &Outcome) {}
        fn finish(&mut self, _: bool) {}
    }
    #[test]
    fn protective_steps_gate_removal_and_allow_confirmed_stop_failure() {
        for failure in [
            "",
            "foreign",
            "owner",
            "owner-duplicate",
            "owner-missing",
            "owner-other-section",
            "disable",
            "confirm-disabled",
            "stop",
            "confirm-stopped",
            "system-active",
        ] {
            let root = tempfile::Builder::new()
                .prefix("uninstall fixture ")
                .tempdir_in("/tmp")
                .unwrap();
            let paths = Paths {
                binary: root.path().join("bin"),
                system: root.path().join("system.service"),
                session: root.path().join("session.service"),
                polkit: root.path().join("rule"),
            };
            std::fs::write(
                &paths.system,
                match failure {
                    "owner" => "[Service]\nUser=other\n",
                    "owner-duplicate" => "[Service]\nUser=user\nUser=user\n",
                    "owner-missing" => "[Service]\nType=simple\n",
                    "owner-other-section" => "[Unit]\nUser=user\n[Service]\nType=simple\n",
                    _ => "[Service]\nUser=user\n",
                },
            )
            .unwrap();
            std::fs::write(&paths.session, "session").unwrap();
            std::fs::write(&paths.polkit, "rule").unwrap();
            let state = Rc::new(RefCell::new(InstallerState {
                user: "user".into(),
                contents: None,
                selinux_tool_missing: None,
                is_selinux_available: false,
            }));
            let mut plan =
                uninstall_plan(&paths, state, Err(io::Error::other("not needed"))).unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let fake = Fake {
                paths: Paths {
                    binary: paths.binary.clone(),
                    system: paths.system.clone(),
                    session: paths.session.clone(),
                    polkit: paths.polkit.clone(),
                },
                failure,
                disabled: false,
                stopped_user: false,
                stopped_system: false,
                calls: calls.clone(),
            };
            let mut ctx = Context {
                executor: StepExecutor::new(Box::new(fake)),
                is_root_requested: false,
                is_root_available: false,
                executable: None,
                temp_dir: root.path().into(),
                effective_uid: 1000,
            };
            let mut report = Capture::default();
            let success =
                Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut report, &|| false);
            let permits_removal = failure == "" || failure == "stop";
            assert_eq!(success, permits_removal, "{failure}");
            assert_eq!(paths.session.exists(), !permits_removal, "{failure}");
            if failure == "stop" {
                assert!(
                    report
                        .0
                        .iter()
                        .any(|(_, status)| *status == Status::Warning)
                );
            }
            if !permits_removal {
                assert!(!calls.borrow().iter().any(|call| call.starts_with("rm ")));
            }
        }
    }

    #[test]
    fn removal_and_reload_failures_continue_without_rollback_or_data_loss() {
        for failure in ["", "remove", "reload"] {
            let root = tempfile::Builder::new()
                .prefix("uninstall fixture ")
                .tempdir_in("/tmp")
                .unwrap();
            let paths = Paths {
                binary: root.path().join("bin"),
                system: root.path().join("system.service"),
                session: root.path().join("session.service"),
                polkit: root.path().join("rule"),
            };
            std::fs::write(&paths.system, "[Service]\nUser=user\n").unwrap();
            std::fs::write(&paths.session, "session").unwrap();
            std::fs::write(&paths.polkit, "rule").unwrap();
            std::fs::write(&paths.binary, "binary").unwrap();
            let source = root.path().join("source");
            std::fs::write(&source, "binary").unwrap();
            let data = root.path().join("config.toml");
            std::fs::write(&data, "user data").unwrap();
            let state = Rc::new(RefCell::new(InstallerState {
                user: "user".into(),
                contents: None,
                selinux_tool_missing: None,
                is_selinux_available: false,
            }));
            let mut source = std::fs::File::open(source).unwrap();
            let mut plan = uninstall_plan(&paths, state, Ok(&mut source)).unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let fake = Fake {
                paths: Paths {
                    binary: paths.binary.clone(),
                    system: paths.system.clone(),
                    session: paths.session.clone(),
                    polkit: paths.polkit.clone(),
                },
                failure,
                disabled: false,
                stopped_user: false,
                stopped_system: false,
                calls: calls.clone(),
            };
            let mut ctx = Context {
                executor: StepExecutor::new(Box::new(fake)),
                is_root_requested: false,
                is_root_available: false,
                executable: None,
                temp_dir: root.path().into(),
                effective_uid: 1000,
            };
            let mut report = Capture::default();
            assert_eq!(
                Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut report, &|| false),
                failure.is_empty()
            );
            let ids = report
                .0
                .iter()
                .map(|(id, _)| id.as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                &ids[10..],
                &[
                    "remove-session",
                    "remove-system",
                    "remove-polkit",
                    "remove-binary",
                    "reload-system",
                    "reload-user"
                ]
            );
            assert!(!paths.session.exists());
            assert_eq!(paths.system.exists(), failure == "remove");
            assert!(!paths.polkit.exists());
            assert!(!paths.binary.exists());
            assert_eq!(std::fs::read_to_string(data).unwrap(), "user data");
            let calls = calls.borrow();
            assert!(
                !calls
                    .iter()
                    .any(|v| v.contains(" enable ") || v.contains(" start "))
            );
            assert!(
                calls
                    .iter()
                    .any(|v| v == "systemctl --system daemon-reload")
            );
            assert!(calls.iter().any(|v| v == "systemctl --user daemon-reload"));
        }
    }

    #[test]
    fn dry_run_root_checks_and_denied_authentication_do_not_mutate() {
        use crate::installer::framework::CommandCall;
        #[derive(Default)]
        struct Detailed {
            statuses: Vec<(String, Status)>,
            commands: Vec<Vec<OsString>>,
        }
        impl Report for Detailed {
            fn step(&mut self, step: &Step, outcome: &Outcome) {
                self.statuses.push((step.id.clone(), outcome.status));
            }
            fn undo(&mut self, _: &Step, _: &Outcome) {}
            fn finish(&mut self, _: bool) {}
            fn step_calls(&mut self, _: &Step, calls: &[CommandCall]) {
                self.commands
                    .extend(calls.iter().map(|call| call.argv.clone()));
            }
        }
        for is_install in [true, false] {
            for (root_requested, denied) in [(false, false), (true, false), (true, true)] {
                let root = tempfile::Builder::new()
                    .prefix("dry run fixture ")
                    .tempdir_in("/tmp")
                    .unwrap();
                let paths = Paths {
                    binary: root.path().join("bin"),
                    system: root.path().join("system.service"),
                    session: root.path().join("session.service"),
                    polkit: root.path().join("rule"),
                };
                std::fs::write(&paths.system, "[Service]\nUser=user\n").unwrap();
                std::fs::write(&paths.session, "session").unwrap();
                std::fs::write(&paths.polkit, "rule").unwrap();
                std::fs::write(root.path().join("qdbus"), "").unwrap();
                std::fs::set_permissions(
                    root.path().join("qdbus"),
                    std::fs::Permissions::from_mode(0o755),
                )
                .unwrap();
                let state = Rc::new(RefCell::new(InstallerState {
                    user: "user".into(),
                    contents: None,
                    selinux_tool_missing: None,
                    is_selinux_available: false,
                }));
                let env = Environment {
                    runtime: Some(root.path().into()),
                    bus: None,
                    session_type: Some("wayland".into()),
                    current_desktop: Some("KDE".into()),
                    service_path: vec![root.path().into()],
                };
                let mut plan = if is_install {
                    install_plan(&paths, state, env)
                } else {
                    uninstall_plan(&paths, state, Err(io::Error::other("not needed"))).unwrap()
                };
                let calls = Rc::new(RefCell::new(Vec::new()));
                let fake = Fake {
                    paths: paths.clone(),
                    failure: if denied { "auth-denied" } else { "" },
                    disabled: false,
                    stopped_user: false,
                    stopped_system: false,
                    calls: calls.clone(),
                };
                let mut ctx = Context {
                    executor: StepExecutor::new(Box::new(fake)),
                    is_root_requested: root_requested,
                    is_root_available: false,
                    executable: None,
                    temp_dir: root.path().into(),
                    effective_uid: 1000,
                };
                let mut report = Detailed::default();
                let success =
                    Runner::default()
                        .run(&mut plan, &mut ctx, Mode::DryRun, &mut report, &|| false);
                if denied {
                    assert!(!success);
                }
                assert!(report.statuses.iter().any(|(id, status)| id == "auth"
                    && *status
                        == if denied {
                            Status::Failed
                        } else if root_requested {
                            Status::Ok
                        } else {
                            Status::Skip
                        }));
                assert_eq!(
                    report.commands.iter().any(|args| args.starts_with(&[
                        OsString::from("sudo"),
                        "-n".into(),
                        "--".into()
                    ])),
                    root_requested && !denied
                );
                assert_eq!(
                    calls.borrow().iter().any(|call| call == "auth"),
                    root_requested
                );
                assert!(report.statuses.iter().any(|(id, _)| id
                    == if is_install {
                        "verify-label"
                    } else {
                        "reload-user"
                    }));
                assert_eq!(
                    std::fs::read_to_string(&paths.system).unwrap(),
                    "[Service]\nUser=user\n"
                );
                assert_eq!(std::fs::read_to_string(&paths.session).unwrap(), "session");
                assert_eq!(std::fs::read_to_string(&paths.polkit).unwrap(), "rule");
                assert!(!paths.binary.exists());
                assert!(!calls.borrow().iter().any(|call| {
                    let words = call.split_whitespace().collect::<Vec<_>>();
                    matches!(words.first(), Some(&"rm" | &"install" | &"restorecon"))
                        || (words.first() == Some(&"systemctl")
                            && words.iter().any(|word| {
                                ["disable", "stop", "start", "enable", "daemon-reload"]
                                    .contains(word)
                            }))
                }));
            }
        }
    }
}
