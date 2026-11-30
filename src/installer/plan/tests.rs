use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    process::Command,
};

use super::*;
use crate::installer::command::Response;

struct Fixture {
    directory: TempDir,
    commands: RefCell<Vec<String>>,
    failures: Vec<String>,
    partial_write: Option<PathBuf>,
    fragment: Option<PathBuf>,
    is_system_fragment_missing: bool,
    is_authenticated: bool,
    has_policy: bool,
    missing_tool: Option<&'static str>,
    interrupted: AtomicBool,
    interrupt_on: Vec<&'static str>,
    is_creating_settings: bool,
    is_enabled: Cell<bool>,
    is_active: [Cell<bool>; 2],
    is_reloaded: Cell<bool>,
}

const USER_NAME: &str = "installer-test";

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let qdbus = directory.path().join("qdbus-qt6");
        fs::write(&qdbus, "").unwrap();
        fs::set_permissions(&qdbus, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(directory.path().join("source"), "running file").unwrap();
        Self {
            directory,
            commands: RefCell::default(),
            failures: Vec::new(),
            partial_write: None,
            fragment: None,
            is_system_fragment_missing: false,
            is_authenticated: true,
            has_policy: false,
            missing_tool: None,
            interrupted: AtomicBool::new(false),
            interrupt_on: Vec::new(),
            is_creating_settings: false,
            is_enabled: Cell::new(false),
            is_active: [Cell::new(false), Cell::new(false)],
            is_reloaded: Cell::new(false),
        }
    }

    fn paths(&self) -> Paths {
        let directory = self.directory.path();
        Paths {
            binary: directory.join("bin/ergo-switcher"),
            system: directory.join("system/ergo-switcher.service"),
            session: Ok(directory.join("systemd/user/ergo-switcher-session.service")),
            polkit: directory.join("polkit/49-ergo-switcher.rules"),
        }
    }

    fn prepare_installed(&self) {
        let paths = self.paths();
        for (path, data) in [
            (paths.binary, "running file"),
            (paths.system, "[Service]\nUser=installer-test\n"),
            (paths.session.unwrap(), "[Service]\n"),
            (paths.polkit, "Polkit"),
        ] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, data).unwrap();
        }
        self.is_enabled.set(true);
        self.is_active.iter().for_each(|active| active.set(true));
    }

    fn plan(&self, operation: Operation, options: Options) -> Plan<'_> {
        let user = User {
            name: USER_NAME.into(),
            passwd: Default::default(),
            uid: getuid(),
            gid: nix::unistd::getgid(),
            gecos: Default::default(),
            dir: self.directory.path().into(),
            shell: "/bin/sh".into(),
        };
        let mut plan = Plan::new(operation, options, user, self.paths(), self);
        plan.is_kde_wayland = true;
        plan.runtime = Some(self.directory.path().as_os_str().into());
        plan.service_path = self.directory.path().as_os_str();
        plan.address = None;
        plan.interrupted = &self.interrupted;
        plan
    }

    fn run_plan(&self, operation: Operation, options: Options) -> bool {
        self.run_from(operation, options, self.directory.path().join("source"))
    }

    fn run_from(&self, operation: Operation, options: Options, path: PathBuf) -> bool {
        let file = File::open(&path);
        self.plan(operation, options)
            .run(file.map(|file| Source { path, file }))
    }

    fn command_position(&self, prefix: &str) -> Option<usize> {
        self.commands
            .borrow()
            .iter()
            .position(|call| call.starts_with(prefix))
    }

    fn assert_no_installed_files(&self) {
        let paths = self.paths();
        for path in [
            paths.binary,
            paths.system,
            paths.session.unwrap(),
            paths.polkit,
        ] {
            assert!(!path.exists(), "{}", path.display());
        }
    }

    fn systemctl(&self, args: &[OsString]) -> Response {
        let is_user = args[0] == "--user";
        let active = &self.is_active[usize::from(!is_user)];
        let paths = self.paths();
        let expected = if is_user {
            paths.session.unwrap()
        } else {
            paths.system
        };
        match args[1].to_str().unwrap() {
            "show" => {
                let fragment = if !is_user && self.is_system_fragment_missing {
                    None
                } else if !is_user && self.is_reloaded.get() && self.fragment.is_some() {
                    self.fragment.clone()
                } else {
                    expected.exists().then_some(expected)
                };
                let load = if fragment.is_some() {
                    "loaded"
                } else {
                    "not-found"
                };
                let unit_file_state = if fragment.is_none() {
                    ""
                } else if !is_user {
                    "static"
                } else if self.is_enabled.get() {
                    "enabled"
                } else {
                    "disabled"
                };
                let active_state = if active.get() { "active" } else { "inactive" };
                let fragment = fragment
                    .as_deref()
                    .map_or("", |path| path.to_str().unwrap());
                success(format!(
                    "LoadState={load}\nActiveState={active_state}\nUnitFileState={unit_file_state}\nFragmentPath={fragment}\n"
                ))
            }
            RELOAD => {
                self.is_reloaded.set(true);
                success("")
            }
            "enable" | DISABLED => {
                self.is_enabled.set(args[1] == "enable");
                success("")
            }
            "is-enabled" => success("enabled\n"),
            "is-active" => success("active\n"),
            "start" => {
                self.is_active.iter().for_each(|active| active.set(true));
                if self.is_creating_settings {
                    fs::write(self.directory.path().join("config.toml"), "settings").unwrap();
                }
                success("")
            }
            STOPPED => {
                active.set(false);
                success("")
            }
            verb => panic!("Unexpected test verb: {verb}"),
        }
    }

    fn run_call(&self, program: &str, args: &[OsString]) -> io::Result<Response> {
        match program {
            "systemctl" => Ok(self.systemctl(args)),
            "install" => {
                let path = Path::new(args.last().unwrap());
                let from = Path::new(&args[args.len() - 2]);
                fs::create_dir_all(path.parent().unwrap())?;
                if self.partial_write.as_deref() == Some(path) {
                    fs::write(path, "partial output")?;
                    return Ok(failure("partial write"));
                }
                fs::copy(from, path)?;
                let mode = u32::from_str_radix(args[2].to_str().unwrap(), 8).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
                Ok(success(""))
            }
            "sh" if args[1] == "command -v \"$1\"" => {
                if self.missing_tool.is_some_and(|tool| args[3] == tool) {
                    return Ok(Response {
                        code: Some(1),
                        stdout: Vec::new(),
                        stderr: Vec::new(),
                    });
                }
                Ok(success("/usr/bin/tool"))
            }
            MATCHPATHCON if args[0] != "-V" && !self.has_policy => Ok(failure("no policy")),
            MATCHPATHCON | RESTORECON | "systemd-analyze" => Ok(success("diagnostics")),
            "sh" | "rm" | "cat" => {
                // Paths come from the fixture and sudo is handled entirely in memory.
                let output = Command::new(program).args(args).output()?;
                Ok(Response {
                    code: output.status.code(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                })
            }
            _ => panic!("Unexpected test command: {program} {args:?}"),
        }
    }
}

impl Executor for Fixture {
    fn run(&self, call: &Call) -> io::Result<Response> {
        let call_text = call.to_string();
        self.commands.borrow_mut().push(call_text.clone());
        if self
            .interrupt_on
            .iter()
            .any(|prefix| call_text.starts_with(prefix))
        {
            self.interrupted.store(true, Ordering::Relaxed);
        }
        if self
            .failures
            .iter()
            .any(|prefix| call_text.starts_with(prefix))
        {
            return Ok(failure("command failed"));
        }
        let (program, args) = call.arguments();
        if program == "sudo" {
            assert_eq!(args[0], "-n");
            return self.run_call(args[1].to_str().unwrap(), &args[2..]);
        }
        self.run_call(program, args)
    }

    fn authenticate(&self) -> io::Result<bool> {
        self.commands.borrow_mut().push(SUDO_AUTH.into());
        Ok(self.is_authenticated)
    }
}

fn success(stdout: impl Into<String>) -> Response {
    Response {
        code: Some(0),
        stdout: stdout.into().into_bytes(),
        stderr: Vec::new(),
    }
}

fn failure(reason: &str) -> Response {
    Response {
        code: Some(1),
        stdout: Vec::new(),
        stderr: reason.as_bytes().into(),
    }
}

const REAL: Options = Options {
    is_dry_run: false,
    is_root_requested: false,
    is_verbose: false,
};
const DRY: Options = Options {
    is_dry_run: true,
    ..REAL
};
const DRY_ROOT: Options = Options {
    is_root_requested: true,
    ..DRY
};

#[test]
fn install_stages_exact_source_writes_scoped_files_and_checks_services_in_order() {
    let fixture = Fixture::new();
    assert!(fixture.run_plan(Operation::Install, REAL));

    let paths = fixture.paths();
    assert_eq!(fs::read_to_string(&paths.binary).unwrap(), "running file");
    assert_eq!(
        paths.binary.metadata().unwrap().permissions().mode() & 0o777,
        0o755
    );
    let system = fs::read_to_string(&paths.system).unwrap();
    assert!(system.contains("User=installer-test\nSupplementaryGroups=input"));
    assert!(system.contains("--xdg-from-user-systemd"));
    assert_eq!(
        paths.system.metadata().unwrap().permissions().mode() & 0o777,
        0o644
    );
    assert!(paths.session.unwrap().is_file());
    assert!(paths.polkit.is_file());

    let index = |prefix| fixture.command_position(prefix).unwrap();
    assert!(index("systemctl --user is-active --quiet") < index(SUDO_AUTH));
    assert!(index(SUDO_AUTH) < index("sudo -n install"));
    assert!(index("sudo -n install") < index("systemd-analyze verify"));
    assert!(index("systemd-analyze verify") < index("sudo -n systemctl --system daemon-reload"));
    assert!(index("systemctl --user enable") < index("systemctl --user is-enabled"));
    assert!(index("systemctl --user is-enabled") < index("systemctl --user start"));
    assert!(index("systemctl --user start") < index("systemctl --system is-active"));
}

#[test]
fn install_preflight_stops_before_auth_on_user_path_conflict_and_before_write_on_auth_failure() {
    let mut fixture = Fixture::new();
    let session = fixture.paths().session.unwrap();
    fs::create_dir_all(session.parent().unwrap()).unwrap();
    fs::write(&session, "existing unit").unwrap();
    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position(SUDO_AUTH).is_none());
    fs::remove_file(session).unwrap();
    fixture.commands.borrow_mut().clear();
    fixture.is_authenticated = false;

    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position(SUDO_AUTH).is_some());
    assert!(fixture.command_position("sudo -n install").is_none());
    fixture.assert_no_installed_files();
}

#[test]
fn conflicting_system_fragment_blocks_start_or_uninstall_even_when_target_is_missing() {
    let mut fixture = Fixture::new();
    fixture.fragment = Some(fixture.directory.path().join("foreign.service"));
    fs::write(fixture.fragment.as_ref().unwrap(), "foreign unit").unwrap();

    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position("systemctl --user start").is_none());
    assert!(
        fixture
            .command_position("systemctl --user enable")
            .is_none()
    );
    assert!(
        fixture
            .command_position("sudo -n systemctl --system stop")
            .is_none()
    );
    fixture.assert_no_installed_files();

    fixture.prepare_installed();
    for has_system_file in [true, false] {
        if !has_system_file {
            fs::remove_file(fixture.paths().system).unwrap();
        }
        fixture.commands.borrow_mut().clear();
        assert!(!fixture.run_plan(Operation::Uninstall, REAL));
        assert!(fixture.command_position(SUDO_AUTH).is_none());
        assert!(
            fixture
                .command_position("systemctl --user disable")
                .is_none()
        );
        assert!(fixture.paths().binary.is_file());
    }
    assert_eq!(
        fs::read_to_string(fixture.fragment.unwrap()).unwrap(),
        "foreign unit"
    );
}

#[test]
fn uninstall_checks_owner_and_user_unit_before_any_changes() {
    let fixture = Fixture::new();
    fixture.prepare_installed();
    let paths = fixture.paths();
    for contents in ["[Service]\nUser=someone-else\n", "[Service]\nUser=\n"] {
        fs::write(&paths.system, contents).unwrap();
        assert!(!fixture.run_plan(Operation::Uninstall, REAL));
        assert!(
            fixture
                .command_position("systemctl --user disable")
                .is_none()
        );
    }

    let mut plan = fixture.plan(Operation::Uninstall, REAL);
    plan.paths.session = Ok(fixture.directory.path().join("different.service"));
    let path = fixture.directory.path().join("source");
    let file = File::open(&path).unwrap();
    assert!(!plan.run(Ok(Source { path, file })));
    assert!(
        fixture
            .command_position("systemctl --user disable")
            .is_none()
    );
    assert!(paths.binary.is_file());
}

#[test]
fn dry_run_never_authenticates_by_default_and_continues_independent_probes() {
    let fixture = Fixture::new();
    let mut plan = fixture.plan(Operation::Install, DRY);
    plan.paths.session = Err("bad XDG_CONFIG_HOME".into());
    let path = fixture.directory.path().join("source");
    let file = File::open(&path).unwrap();
    assert!(!plan.run(Ok(Source { path, file })));
    assert!(fixture.command_position("sudo").is_none());
    assert!(
        fixture
            .command_position("systemctl --system show")
            .is_some()
    );
    assert!(fixture.command_position("matchpathcon --").is_some());
    fixture.assert_no_installed_files();
}

#[test]
fn dry_run_checks_nearest_existing_parent_in_both_modes_without_writing() {
    let fixture = Fixture::new();
    assert!(fixture.run_plan(Operation::Install, DRY_ROOT));
    assert!(fixture.command_position(SUDO_AUTH).is_some());
    assert!(fixture.command_position("sudo -n install").is_none());
    assert!(
        fixture
            .command_position("systemctl --user daemon-reload")
            .is_none()
    );
    let expected = format!(
        "sh -c 'test -d \"$1\" && test -x \"$1\" && test -w \"$1\"' sh {}",
        fixture.directory.path().display()
    );
    assert!(
        fixture
            .commands
            .borrow()
            .iter()
            .any(|command| command.ends_with(&expected))
    );
    fixture.assert_no_installed_files();

    fixture.prepare_installed();
    fixture.commands.borrow_mut().clear();
    assert!(fixture.run_plan(Operation::Uninstall, DRY_ROOT));
    assert!(
        fixture
            .commands
            .borrow()
            .iter()
            .any(|command| command.starts_with("sudo -n sh -c 'test -d"))
    );
    assert!(fixture.command_position("sudo -n rm").is_none());
    assert!(
        fixture
            .command_position("systemctl --user disable")
            .is_none()
    );
    assert!(fixture.paths().binary.is_file());
}

#[test]
fn dry_run_with_failed_auth_continues_unprivileged_permission_checks() {
    let mut fixture = Fixture::new();
    fixture.is_authenticated = false;
    assert!(!fixture.run_plan(Operation::Install, DRY_ROOT));
    let auth = fixture.command_position(SUDO_AUTH).unwrap();
    let inspect_user_parent = fixture.command_position("sh -c 'test -d").unwrap();
    assert!(auth < inspect_user_parent);
    assert!(fixture.command_position("sudo -n").is_none());
    fixture.assert_no_installed_files();
}

#[test]
fn partial_file_write_and_interrupt_each_undo_changes_including_created_directories() {
    let mut fixture = Fixture::new();
    let paths = fixture.paths();
    fixture.partial_write = Some(paths.system.clone());
    assert!(!fixture.run_plan(Operation::Install, REAL));
    fixture.assert_no_installed_files();
    assert!(!paths.system.parent().unwrap().exists());

    fixture.partial_write = None;
    fixture.commands.borrow_mut().clear();
    fixture.interrupt_on = vec!["sudo -n install", "sudo -n rm"];
    assert!(!fixture.run_plan(Operation::Install, REAL));
    fixture.assert_no_installed_files();
    assert!(fixture.command_position("sudo -n rm").is_some());
    assert!(fixture.command_position("systemd-analyze").is_none());
}

#[test]
fn rollback_continues_after_stop_error_and_saves_application_data() {
    let mut fixture = Fixture::new();
    fixture.failures = vec![
        "systemctl --system is-active ergo-switcher.service".into(),
        "systemctl --user stop".into(),
    ];
    fixture.is_creating_settings = true;
    let config = fixture.directory.path().join("config.toml");
    assert!(!fixture.run_plan(Operation::Install, REAL));
    fixture.assert_no_installed_files();
    assert!(fixture.command_position("systemctl --user stop").is_some());
    assert!(
        fixture
            .command_position("sudo -n systemctl --system stop")
            .is_some()
    );
    assert!(
        fixture
            .command_position("systemctl --user disable")
            .is_some()
    );
    assert_eq!(fs::read_to_string(config).unwrap(), "settings");
}

#[test]
fn system_unit_missing_after_reload_rolls_back_before_enabling() {
    let mut fixture = Fixture::new();
    fixture.is_system_fragment_missing = true;
    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(
        fixture
            .command_position("systemctl --user daemon-reload")
            .is_some()
    );
    assert!(
        fixture
            .command_position("systemctl --user enable")
            .is_none()
    );
    assert!(fixture.command_position("systemctl --user start").is_none());
    fixture.assert_no_installed_files();
}

#[test]
fn selinux_runs_both_tools_with_policy_and_rolls_back_on_verify_error() {
    let mut fixture = Fixture::new();
    fixture.has_policy = true;
    fixture.failures = vec!["matchpathcon -V".into()];
    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position("sudo -n restorecon").is_some());
    assert!(fixture.command_position("matchpathcon -V").is_some());
    fixture.assert_no_installed_files();

    fixture.failures.clear();
    fixture.commands.borrow_mut().clear();
    fixture.missing_tool = Some(RESTORECON);
    assert!(fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position("sudo -n restorecon").is_none());
    assert!(fixture.command_position("matchpathcon -V").is_none());
}

#[test]
fn uninstall_blocks_on_disable_error_or_running_service_but_tolerates_stop_error_after_confirmation()
 {
    let mut fixture = Fixture::new();
    fixture.prepare_installed();
    fixture.failures = vec!["systemctl --user disable".into()];
    assert!(!fixture.run_plan(Operation::Uninstall, REAL));
    assert!(fixture.command_position("sudo -n rm").is_none());
    assert!(fixture.paths().system.exists());

    fixture.failures = vec!["sudo -n systemctl --system stop".into()];
    assert!(!fixture.run_plan(Operation::Uninstall, REAL));
    assert!(fixture.command_position("sudo -n rm").is_none());
    assert!(fixture.paths().system.exists());

    fixture.is_active[1].set(false);
    assert!(fixture.run_plan(Operation::Uninstall, REAL));
    fixture.assert_no_installed_files();
    fixture.failures.clear();
    assert!(fixture.run_plan(Operation::Uninstall, REAL));
}

#[test]
fn uninstall_attempts_remaining_removals_and_keeps_running_binary_through_a_symlink() {
    let mut fixture = Fixture::new();
    fixture.prepare_installed();
    let paths = fixture.paths();
    fixture.failures = vec![format!("sudo -n rm -f -- {}", paths.system.display())];
    let alias = fixture.directory.path().join("running");
    symlink(&paths.binary, &alias).unwrap();

    assert!(!fixture.run_from(Operation::Uninstall, REAL, alias.clone()));
    assert!(paths.system.is_file());
    assert!(paths.binary.is_file());
    assert!(!paths.polkit.exists());
    assert!(!paths.session.unwrap().exists());

    fixture.failures.clear();
    assert!(fixture.run_from(Operation::Uninstall, REAL, alias));
    assert!(paths.binary.is_file());
}

#[test]
fn uninstall_binary_mismatch_or_read_error_stops_before_other_steps_in_both_modes() {
    let fixture = Fixture::new();
    fixture.prepare_installed();
    let binary = fixture.paths().binary;
    fs::write(&binary, "different bytes").unwrap();
    for options in [REAL, DRY, DRY_ROOT] {
        assert!(!fixture.run_plan(Operation::Uninstall, options));
    }
    assert!(fixture.commands.borrow().is_empty());

    fs::remove_file(&binary).unwrap();
    symlink(binary.with_extension("missing"), &binary).unwrap();
    assert!(!fixture.run_plan(Operation::Uninstall, DRY));
    assert!(fixture.commands.borrow().is_empty());
}

#[test]
fn invocation_rejects_both_real_and_effective_root() {
    let root = nix::unistd::Uid::from_raw(0);
    let user = nix::unistd::Uid::from_raw(1000);
    assert!(check_invocation(root, root).is_err());
    assert!(check_invocation(user, root).is_err());
    assert!(check_invocation(root, user).is_err());
    assert!(check_invocation(user, user).is_ok());
}

#[test]
fn dry_run_reports_parent_permission_errors_for_creation_and_deletion() {
    if geteuid().is_root() {
        return;
    }
    let fixture = Fixture::new();
    let session = fixture.paths().session.unwrap();
    let parent = session.parent().unwrap();
    fs::create_dir_all(parent).unwrap();
    for is_creating in [true, false] {
        if !is_creating {
            fs::write(&session, "unit").unwrap();
        }
        fs::set_permissions(parent, fs::Permissions::from_mode(0o500)).unwrap();
        let reason = files::inspect_parent(&fixture, &session, false, is_creating).unwrap_err();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reason.contains(&parent.display().to_string()));
    }
}

#[test]
fn install_stops_before_auth_when_qdbus_or_systemd_is_unavailable() {
    let mut fixture = Fixture::new();
    fs::remove_file(fixture.directory.path().join("qdbus-qt6")).unwrap();
    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position(SUDO_AUTH).is_none());

    let qdbus = fixture.directory.path().join("qdbus-qt6");
    fs::write(&qdbus, "").unwrap();
    fs::set_permissions(qdbus, fs::Permissions::from_mode(0o755)).unwrap();
    fixture.failures = vec!["systemctl --system show".into()];
    assert!(!fixture.run_plan(Operation::Install, REAL));
    assert!(fixture.command_position(SUDO_AUTH).is_none());
    fixture.assert_no_installed_files();
}

#[test]
fn reports_the_kept_binary_relative_to_the_invocation_directory() {
    assert_eq!(
        relative_path(
            Path::new("/usr/local/bin/ergo-switcher"),
            Path::new("/usr/local")
        ),
        Path::new("bin/ergo-switcher")
    );
    assert_eq!(
        relative_path(
            Path::new("/usr/local/bin/ergo-switcher"),
            Path::new("/home/user")
        ),
        Path::new("../../usr/local/bin/ergo-switcher")
    );
}
