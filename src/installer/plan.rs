mod file_steps;
mod selinux;
#[cfg(test)]
mod tests;

use std::{
    collections::HashSet,
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use nix::{
    fcntl::{Flock, FlockArg},
    sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction},
    unistd::{User, geteuid, getuid},
};
use tempfile::TempDir;

use super::{
    Operation,
    cli::Options,
    command::{Call, Executor},
    context::{BinaryRemoval, Component, Paths, SYSTEM_PATH, Source, UnitContents},
    files,
    report::{Report, Status, error, notice},
    systemd::Manager,
};

const SUDO_AUTH: &str = "sudo -v";
const RESTORECON: &str = "restorecon";
const MATCHPATHCON: &str = "matchpathcon";
const LOCK_DIRECTORY: &str = "/etc/systemd";
const STOPPED: &str = "stop";
const DISABLED: &str = "disable";
const RELOAD: &str = "daemon-reload";

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_: std::ffi::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub(super) struct InterruptHandler(SigAction);

impl InterruptHandler {
    pub fn install() -> io::Result<Self> {
        INTERRUPTED.store(false, Ordering::Relaxed);
        let action = SigAction::new(
            SigHandler::Handler(interrupt),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        // The signal handler only stores a value in a lock-free atomic.
        unsafe { sigaction(Signal::SIGINT, &action) }
            .map(Self)
            .map_err(io::Error::from)
    }
}

impl Drop for InterruptHandler {
    fn drop(&mut self) {
        // Restore the process disposition that was in effect before the installer started.
        let _ = unsafe { sigaction(Signal::SIGINT, &self.0) };
    }
}

pub(super) fn invoking_user() -> Result<User, String> {
    let uid = getuid();
    check_invocation(uid, geteuid())?;
    let user = User::from_uid(uid)
        .map_err(|error| format!("Cannot determine the invoking user: {error}"))?
        .ok_or_else(|| format!("No account found for UID {uid}"))?;
    if !files::is_account_name(&user.name) {
        return Err(format!(
            "Unsupported account name for a systemd unit: {}",
            user.name
        ));
    }
    Ok(user)
}

fn check_invocation(uid: nix::unistd::Uid, effective_uid: nix::unistd::Uid) -> Result<(), String> {
    if uid.is_root() || effective_uid.is_root() {
        return Err(
            "Run this command as a regular user. Ergo Switcher invokes sudo when needed.".into(),
        );
    }
    Ok(())
}

pub(super) fn acquire_lock() -> Result<Flock<File>, String> {
    // Lock the shared systemd configuration directory without creating a lock file.
    let file = File::open(LOCK_DIRECTORY)
        .map_err(|error| format!("Cannot open {LOCK_DIRECTORY}: {error}"))?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| {
        format!("Cannot lock installer operations at {LOCK_DIRECTORY}: {error}")
    })
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Config,
    Runtime,
    Desktop,
    Target(&'static str),
    Qdbus,
    FreeUnit(Manager),
    Authenticate,
    InstallPath(Component),
    Create(Component),
    Selinux,
    Label(bool),
    Verify(Manager),
    Reload(Manager),
    Fragment(Manager),
    Enable,
    Enabled,
    Start,
    Active(Manager),
    Owner,
    Disable,
    Disabled,
    Stop(Manager),
    Stopped(Manager),
    Remove(Component),
}

fn install_plan() -> Vec<Step> {
    use {
        Manager::{System, User},
        Step::*,
    };
    let mut steps = vec![
        Config,
        Runtime,
        Desktop,
        Target("graphical-session.target"),
        Target("plasma-workspace.target"),
        Qdbus,
        FreeUnit(User),
        FreeUnit(System),
        InstallPath(Component::Session),
        Authenticate,
    ];
    steps.extend(
        Component::INSTALL
            .into_iter()
            .filter(|component| component.is_privileged())
            .map(InstallPath),
    );
    steps.extend([Selinux]);
    steps.extend(Component::INSTALL.map(Create));
    steps.extend([
        Label(false),
        Label(true),
        Verify(System),
        Verify(User),
        Reload(System),
        Reload(User),
        Fragment(User),
        Fragment(System),
        Enable,
        Enabled,
        Start,
        Active(User),
        Active(System),
    ]);
    steps
}

fn uninstall_plan() -> Vec<Step> {
    use {
        Manager::{System, User},
        Step::*,
    };
    let mut steps = vec![
        Config,
        Fragment(User),
        Fragment(System),
        Authenticate,
        Owner,
        Disable,
        Disabled,
        Stop(User),
        Stop(System),
        Stopped(User),
        Stopped(System),
    ];
    steps.extend(Component::REMOVE.map(Remove));
    steps.extend([Reload(System), Reload(User)]);
    steps
}

#[derive(Clone, Copy)]
enum Labeling {
    Unknown,
    Skip,
    Unavailable(&'static str),
    Apply,
}

pub(super) struct Plan<'a> {
    operation: Operation,
    options: Options,
    user: User,
    paths: Paths,
    source: Option<Source>,
    binary_removal: BinaryRemoval,
    executor: &'a dyn Executor,
    interrupted: &'a AtomicBool,
    service_path: &'a OsStr,
    runtime: Option<OsString>,
    address: Option<OsString>,
    is_kde_wayland: bool,
    report: Report,
    contents: Option<UnitContents>,
    staging: Option<TempDir>,
    labeling: Labeling,
    is_root_available: bool,
    is_root_needed: bool,
    failed_install_paths: HashSet<Component>,
    rollback: Vec<Call>,
    failures: Vec<String>,
}

impl<'a> Plan<'a> {
    pub fn new(
        operation: Operation,
        options: Options,
        user: User,
        paths: Paths,
        executor: &'a dyn Executor,
    ) -> Self {
        Self {
            operation,
            options,
            user,
            paths,
            executor,
            interrupted: &INTERRUPTED,
            service_path: OsStr::new(SYSTEM_PATH),
            runtime: env::var_os("XDG_RUNTIME_DIR"),
            address: env::var_os("DBUS_SESSION_BUS_ADDRESS"),
            is_kde_wayland: is_kde_wayland(),
            source: None,
            binary_removal: BinaryRemoval::Missing,
            report: Report::new(options),
            contents: None,
            staging: None,
            labeling: Labeling::Unknown,
            is_root_available: false,
            is_root_needed: false,
            failed_install_paths: HashSet::new(),
            rollback: Vec::new(),
            failures: Vec::new(),
        }
    }

    pub fn run(mut self, source: io::Result<Source>) -> bool {
        if let Err(reason) = self.inspect_binary(source) {
            self.report
                .status("Check running and installed binaries", Status::Failed);
            error(&reason);
            return false;
        }
        let steps = match self.operation {
            Operation::Install => install_plan(),
            Operation::Uninstall => uninstall_plan(),
        };
        for step in steps {
            if self.is_interrupted() {
                break;
            }
            let description = self.describe(step);
            match self.run_step(step, &description) {
                Ok(status) => {
                    self.is_root_needed |= status == Status::NeedRoot;
                    self.report.status(&description, status);
                }
                Err(reason) => {
                    self.report.status(&description, Status::Failed);
                    error(&reason);
                    self.show_manual_action(step);
                    self.failures.push(description);
                    if let Step::InstallPath(component) = step {
                        self.failed_install_paths.insert(component);
                    }
                    if !self.options.is_dry_run
                        && !matches!(step, Step::Remove(_) | Step::Reload(_))
                    {
                        break;
                    }
                    if !self.options.is_dry_run && self.operation == Operation::Install {
                        break;
                    }
                }
            }
        }
        if self.is_interrupted() {
            if !self.rollback.is_empty() {
                error("Installation interrupted. Rolling back...");
            }
            self.failures.push(
                if self.is_install() {
                    "Installation interrupted"
                } else {
                    "Uninstall interrupted"
                }
                .into(),
            );
        }
        self.finish()
    }

    fn inspect_binary(&mut self, source: io::Result<Source>) -> Result<(), String> {
        if self.operation == Operation::Install {
            let source =
                source.map_err(|error| format!("Cannot read the running binary: {error}"))?;
            self.source = Some(source);
            return Ok(());
        }
        self.binary_removal = super::context::binary_removal(source, &self.paths.binary)?;
        Ok(())
    }

    fn is_interrupted(&self) -> bool {
        !self.options.is_dry_run && self.interrupted.load(Ordering::Relaxed)
    }

    fn is_install(&self) -> bool {
        self.operation == Operation::Install
    }

    fn describe(&self, step: Step) -> String {
        use Step::*;
        match step {
            Config => "Check the configuration directory".into(),
            Runtime => "Check XDG_RUNTIME_DIR and prepare service environment".into(),
            Desktop => "Check for an active KDE Wayland session".into(),
            Target(target) => format!("Check that {target} is active"),
            Qdbus => format!("Find qdbus in service PATH={SYSTEM_PATH}"),
            Authenticate => SUDO_AUTH.into(),
            InstallPath(component) => self.describe_path("check destination", component),
            Create(component) => self.describe_path("create", component),
            Remove(Component::Binary) if self.binary_removal == BinaryRemoval::Keep => {
                format!("Keep the running binary {}", self.paths.binary.display())
            }
            Remove(component) => self.describe_path("remove", component),
            Selinux => "Check SELinux labeling availability".into(),
            Label(is_verify) => self.describe_label(is_verify),
            FreeUnit(manager) => format!(
                "Check that {} is available for installation",
                manager.service()
            ),
            Fragment(manager) => format!("Check the unit file loaded for {}", manager.service()),
            Verify(manager) => format!("Verify unit file for {}", manager.service()),
            Reload(manager) => manager.mutate(RELOAD).to_string(),
            Enable => Manager::User.change_service("enable").to_string(),
            Enabled => Manager::User
                .call("is-enabled")
                .arg(Manager::User.service())
                .to_string(),
            Start => Manager::User.change_service("start").to_string(),
            Active(manager) => manager.call("is-active").arg(manager.service()).to_string(),
            Owner => format!("Check User= in {}", self.paths.system.display()),
            Disable => Manager::User.change_service(DISABLED).to_string(),
            Disabled => format!(
                "Confirm autostart is disabled for {}",
                Manager::User.service()
            ),
            Stop(manager) => manager.change_service(STOPPED).to_string(),
            Stopped(manager) => format!("Confirm {} is stopped or missing", manager.service()),
        }
    }

    fn describe_path(&self, action: &str, component: Component) -> String {
        let account = if component.is_privileged() {
            "root"
        } else {
            "user"
        };
        if let Some(path) = component.path(&self.paths) {
            return format!("[{action} as {account}]: {}", path.display());
        }
        format!(
            "[{action} as {account}]: <configuration directory>/systemd/user/{}",
            component.staging_name()
        )
    }

    fn run_step(&mut self, step: Step, description: &str) -> Result<Status, String> {
        use Step::*;
        let executor = self.executor;
        match step {
            Config => self
                .paths
                .session
                .as_ref()
                .map(|_| Status::Ok)
                .map_err(Clone::clone),
            Runtime => {
                self.contents = Some(UnitContents::with_runtime(
                    self.runtime.take(),
                    self.address.take(),
                    &self.user.name,
                )?);
                Ok(Status::Ok)
            }
            Desktop if self.is_kde_wayland => Ok(Status::Ok),
            Desktop => Err("An active KDE Wayland session is required".into()),
            Target(target) => self.call(
                &Manager::User.call("is-active").arg("--quiet").arg(target),
                false,
            ),
            Qdbus => {
                crate::kde::find_qdbus(self.service_path).map_err(|error| error.to_string())?;
                Ok(Status::Ok)
            }
            FreeUnit(manager) => {
                manager.state(executor)?.check_unoccupied()?;
                Ok(Status::Ok)
            }
            Authenticate => self.authenticate(),
            InstallPath(component) => self.install_path(component),
            Create(component) => self.create(component, description),
            Selinux => self.check_selinux(),
            Label(is_verify) => self.label(is_verify),
            Verify(manager) => self.verify_unit(manager),
            Fragment(manager) => self.fragment(manager),
            Reload(manager) => self.mutation(&manager.mutate(RELOAD)),
            Enable => {
                if !self.options.is_dry_run {
                    self.rollback.push(Manager::User.change_service(DISABLED));
                }
                self.mutation(&Manager::User.change_service("enable"))
            }
            Enabled => self.confirm_enabled(),
            Start => {
                if !self.options.is_dry_run {
                    self.rollback.extend([
                        Manager::System.change_service(STOPPED),
                        Manager::User.change_service(STOPPED),
                    ]);
                }
                self.mutation(&Manager::User.change_service("start"))
            }
            Active(manager) => self.mutation(&manager.call("is-active").arg(manager.service())),
            Owner => self.owner(),
            Disable => self.disable(),
            Disabled if self.options.is_dry_run => Ok(Status::Skipped),
            Disabled => {
                let state = Manager::User.state(executor)?;
                state.check_disabled()?;
                Ok(if state.is_missing() {
                    Status::Missing
                } else {
                    Status::Ok
                })
            }
            Stop(manager) => self.stop(manager),
            Stopped(_) if self.options.is_dry_run => Ok(Status::Skipped),
            Stopped(manager) => {
                let state = manager.state(executor)?;
                state.check_stopped()?;
                Ok(if state.is_missing() {
                    Status::Missing
                } else {
                    Status::Ok
                })
            }
            Remove(component) => self.remove(component, description),
        }
    }

    fn confirm_enabled(&self) -> Result<Status, String> {
        if self.options.is_dry_run {
            return Ok(Status::Skipped);
        }
        let call = Manager::User
            .call("is-enabled")
            .arg(Manager::User.service());
        let response = self
            .executor
            .run(&call)
            .map_err(|error| format!("{call}: {error}"))?;
        response
            .check()
            .map_err(|error| format!("{call}: {error}"))?;
        if response.stdout.trim_ascii() != b"enabled" {
            return Err(format!(
                "{call}: expected enabled, got {}",
                String::from_utf8_lossy(response.stdout.trim_ascii())
            ));
        }
        Ok(Status::Ok)
    }

    fn authenticate(&mut self) -> Result<Status, String> {
        if self.options.is_dry_run && !self.options.is_root_requested {
            return Ok(Status::Skipped);
        }
        match self.executor.authenticate() {
            Ok(true) => {
                self.is_root_available = true;
                Ok(Status::Ok)
            }
            Ok(false) => Err("sudo authentication failed or was cancelled".into()),
            Err(error) => Err(format!("{SUDO_AUTH}: {error}")),
        }
    }

    fn call(&self, call: &Call, is_diagnostic: bool) -> Result<Status, String> {
        let response = self
            .executor
            .run(call)
            .map_err(|error| format!("{call}: {error}"))?;
        if is_diagnostic {
            self.report.diagnostics(call, &response);
        }
        response
            .check()
            .map_err(|error| format!("{call}: {error}"))?;
        Ok(Status::Ok)
    }

    fn mutation(&self, call: &Call) -> Result<Status, String> {
        if self.options.is_dry_run {
            return Ok(Status::Skipped);
        }
        self.call(call, false)
    }

    fn fragment(&self, manager: Manager) -> Result<Status, String> {
        if self.is_install() && self.options.is_dry_run {
            return Ok(Status::Skipped);
        }
        let path = match manager {
            Manager::User => match self.paths.session.as_ref() {
                Ok(path) => path,
                Err(_) => return Ok(Status::Skipped),
            },
            Manager::System => &self.paths.system,
        };
        let state = manager.state(self.executor)?;
        state.check_fragment(path, self.is_install())?;
        Ok(if state.is_missing() {
            Status::Missing
        } else {
            Status::Ok
        })
    }

    fn verify_unit(&self, manager: Manager) -> Result<Status, String> {
        if self.options.is_dry_run {
            return Ok(Status::Skipped);
        }
        let mut call = Call::new("systemd-analyze", ["verify"]);
        let path = match manager {
            Manager::User => {
                call = Call::new("systemd-analyze", ["--user", "verify"]);
                self.paths.session.as_ref().map_err(Clone::clone)?
            }
            Manager::System => &self.paths.system,
        };
        self.call(&call.arg(path), true)
    }

    fn owner(&self) -> Result<Status, String> {
        let path = &self.paths.system;
        let is_privileged = self.is_root_available;
        let exists = files::exists(self.executor, path, is_privileged);
        let is_present = match exists {
            Ok(is_present) => is_present,
            Err(error)
                if self.options.is_dry_run
                    && !is_privileged
                    && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                return Ok(Status::NeedRoot);
            }
            Err(error) => return Err(error.to_string()),
        };
        if !is_present {
            return Ok(Status::Missing);
        }
        match files::read_text(self.executor, path, is_privileged) {
            Ok(contents) => {
                files::check_owner(&contents, &self.user)?;
                Ok(Status::Ok)
            }
            Err(error)
                if self.options.is_dry_run
                    && !is_privileged
                    && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                Ok(Status::NeedRoot)
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn disable(&self) -> Result<Status, String> {
        let manager = Manager::User;
        let state = manager.state(self.executor)?;
        if state.is_missing() && state.is_disabled() {
            return Ok(Status::Missing);
        }
        if state.is_disabled() {
            return Ok(Status::Skipped);
        }
        self.mutation(&manager.change_service(DISABLED))
    }

    fn stop(&self, manager: Manager) -> Result<Status, String> {
        let state = manager.state(self.executor)?;
        if state.is_missing() {
            return Ok(Status::Missing);
        }
        let call = manager.change_service(STOPPED);
        match self.mutation(&call) {
            Ok(status) => Ok(status),
            Err(reason) => {
                error(&format!(
                    "{reason}\nIf needed, run `{call}` and retry uninstall."
                ));
                Ok(Status::Warning)
            }
        }
    }

    fn show_manual_action(&self, step: Step) {
        if self.is_install() || self.options.is_dry_run {
            return;
        }
        use Step::*;
        let action = match step {
            Config | Fragment(Manager::User) => "Use the XDG_CONFIG_HOME from the original installation, then retry uninstall.".into(),
            Fragment(Manager::System) => format!("Inspect `systemctl --system cat {}` and resolve the unit file before retrying uninstall.", Manager::System.service()),
            Owner => format!("Inspect User= in {}; run uninstall from that account.", self.paths.system.display()),
            Authenticate => "Run `sudo -v` to authenticate, then retry uninstall.".into(),
            Disable | Disabled => "Run `systemctl --user disable ergo-switcher-session.service`, then retry uninstall.".into(),
            Stop(manager) | Stopped(manager) => format!("Run `{}` and verify the service stopped, then retry uninstall.", manager.change_service(STOPPED)),
            Remove(component) => match component.path(&self.paths) {
                Some(path) => format!("Remove the file manually with `{}`.", files::remove(path, component.is_privileged())),
                None => return,
            },
            Reload(manager) => format!("Run `{}`.", manager.mutate(RELOAD)),
            _ => return,
        };
        error(&action);
    }

    fn finish(&self) -> bool {
        if !self.failures.is_empty() {
            if self.is_install() && !self.options.is_dry_run {
                self.rollback();
            } else if !self.options.is_dry_run {
                error("Uninstall failed:");
                for failure in &self.failures {
                    error(&format!("  {failure}"));
                }
            }
            return false;
        }
        if self.options.is_dry_run {
            if self.is_root_needed {
                notice("Add --root to check paths that require elevated privileges.");
            }
            notice("Dry run complete.");
        } else if self.is_install() {
            notice("Ergo Switcher started and autostart enabled.");
            if matches!(self.labeling, Labeling::Apply) {
                notice("SELinux label applied and verified.");
            }
        } else {
            notice("Uninstall complete.");
            if self.binary_removal == BinaryRemoval::Keep {
                let cwd = env::current_dir();
                let binary = cwd.as_deref().map_or_else(
                    |_| self.paths.binary.clone(),
                    |cwd| relative_path(&self.paths.binary, cwd),
                );
                notice(&format!(
                    "You can now remove this binary: `{}`",
                    binary.display()
                ));
            }
        }
        true
    }

    fn rollback(&self) {
        if self.rollback.is_empty() {
            return;
        }
        let reload = Manager::BOTH.map(|manager| manager.mutate(RELOAD));
        let mut failures = Vec::new();
        for call in self.rollback.iter().rev().chain(&reload) {
            let description = format!("Rollback: {call}");
            match self.call(call, false) {
                Ok(status) => self.report.status(&description, status),
                Err(error) => {
                    self.report.status(&description, Status::Failed);
                    failures.push(error);
                }
            }
        }
        if !failures.is_empty() {
            error("Rollback actions that failed:");
            for failure in failures {
                error(&format!("  {failure}"));
            }
        }
    }
}

fn is_kde_wayland() -> bool {
    env::var_os("XDG_SESSION_TYPE").as_deref() == Some(OsStr::new("wayland"))
        && env::var("XDG_CURRENT_DESKTOP")
            .is_ok_and(|desktop| desktop.split(':').any(|name| name == "KDE"))
}

fn relative_path(target: &Path, cwd: &Path) -> PathBuf {
    let mut base = cwd;
    let mut path = PathBuf::new();
    while target.strip_prefix(base).is_err() {
        let Some(parent) = base.parent() else {
            return target.to_owned();
        };
        path.push("..");
        base = parent;
    }
    if let Ok(suffix) = target.strip_prefix(base) {
        path.push(suffix);
    }
    path
}
