use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::rc::Rc;

use super::plan::{Environment, install_plan, uninstall_plan};
use super::{InstallerState, Paths, validate_user};
use crate::installer::cli::{Operation, Options};
use crate::installer::framework::{Context, Executor, Plan, ProcessExecutor, StepExecutor};

pub trait Host {
    fn uids(&self) -> (u32, u32);
    fn user(&self, uid: u32) -> io::Result<String>;
    fn config_home(&self) -> Option<OsString>;
    fn home(&self) -> Option<OsString>;
    fn environment(&self) -> Environment;
    fn executor(&self) -> Box<dyn Executor>;
    fn open_executable(&self) -> io::Result<File>;
    fn temp_dir(&self) -> PathBuf;
    fn paths(
        &self,
        config: Option<&std::ffi::OsStr>,
        home: Option<&std::ffi::OsStr>,
    ) -> io::Result<Paths> {
        Paths::from_environment(config, home)
    }
}

pub struct SystemHost;
impl Host for SystemHost {
    fn uids(&self) -> (u32, u32) {
        (
            nix::unistd::getuid().as_raw(),
            nix::unistd::geteuid().as_raw(),
        )
    }
    fn user(&self, uid: u32) -> io::Result<String> {
        nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(uid))
            .map_err(io::Error::other)?
            .map(|user| user.name)
            .ok_or_else(|| io::Error::other(format!("Cannot find user for UID {uid}")))
    }
    fn config_home(&self) -> Option<OsString> {
        std::env::var_os("XDG_CONFIG_HOME")
    }
    fn home(&self) -> Option<OsString> {
        std::env::var_os("HOME")
    }
    fn environment(&self) -> Environment {
        Environment::from_process()
    }
    fn executor(&self) -> Box<dyn Executor> {
        Box::new(ProcessExecutor)
    }
    fn open_executable(&self) -> io::Result<File> {
        File::open("/proc/self/exe")
    }
    fn temp_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

pub struct Prepared {
    pub context: Context,
    pub plan: Plan,
}
pub struct Validated {
    user: String,
    pub(super) paths: Paths,
    effective_uid: u32,
}
pub fn validate(host: &dyn Host) -> io::Result<Validated> {
    let (uid, effective_uid) = host.uids();
    if uid == 0 || effective_uid == 0 {
        return Err(io::Error::other(
            "Run as a regular user. The installer invokes sudo when needed.",
        ));
    }
    let user = host.user(uid)?;
    validate_user(&user)?;
    let paths = host.paths(host.config_home().as_deref(), host.home().as_deref())?;
    Ok(Validated {
        user,
        paths,
        effective_uid,
    })
}
pub fn prepare(host: &dyn Host, operation: Operation, options: Options) -> io::Result<Prepared> {
    prepare_validated(host, operation, options, validate(host)?)
}
pub fn prepare_validated(
    host: &dyn Host,
    operation: Operation,
    options: Options,
    validated: Validated,
) -> io::Result<Prepared> {
    let Validated {
        user,
        paths,
        effective_uid,
    } = validated;
    let source = host.open_executable();
    let state = Rc::new(RefCell::new(InstallerState {
        user,
        contents: None,
        selinux_tool_missing: None,
        is_selinux_available: false,
    }));
    let (plan, executable) = match operation {
        Operation::Install => {
            let source = source?;
            (
                install_plan(&paths, state, host.environment()),
                Some(source),
            )
        }
        Operation::Uninstall => {
            let mut source = source;
            let plan = uninstall_plan(
                &paths,
                state,
                source
                    .as_mut()
                    .map_err(|error| io::Error::new(error.kind(), error.to_string())),
            )?;
            (plan, source.ok())
        }
    };
    let context = Context {
        executor: StepExecutor::new(host.executor()),
        is_root_requested: options.is_root_requested,
        is_root_available: false,
        executable,
        temp_dir: host.temp_dir(),
        effective_uid,
    };
    Ok(Prepared { context, plan })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{CommandOutput, Status};
    use std::path::Path;

    struct FakeExecutor;
    impl Executor for FakeExecutor {
        fn run(&mut self, args: &[OsString], _: bool) -> io::Result<CommandOutput> {
            if args[0] == "systemctl" {
                let stdout = if args.iter().any(|arg| arg == "show") {
                    b"LoadState=not-found\nActiveState=inactive\nUnitFileState=\nFragmentPath=\n"
                        .to_vec()
                } else {
                    vec![]
                };
                return Ok(CommandOutput::new(Some(0), stdout, vec![]));
            }
            if args[0] == "install" {
                std::fs::copy(
                    Path::new(&args[args.len() - 2]),
                    Path::new(&args[args.len() - 1]),
                )?;
                return Ok(CommandOutput::new(Some(0), vec![], vec![]));
            }
            ProcessExecutor.run(args, false)
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            Ok(true)
        }
    }
    struct FakeHost {
        root: PathBuf,
        uid: u32,
        euid: u32,
        config: Option<OsString>,
        source: PathBuf,
        replace_on_open: bool,
    }
    impl Host for FakeHost {
        fn uids(&self) -> (u32, u32) {
            (self.uid, self.euid)
        }
        fn user(&self, _: u32) -> io::Result<String> {
            Ok("fixture".into())
        }
        fn config_home(&self) -> Option<OsString> {
            self.config.clone()
        }
        fn home(&self) -> Option<OsString> {
            None
        }
        fn environment(&self) -> Environment {
            Environment {
                runtime: Some(self.root.as_os_str().into()),
                bus: None,
                session_type: Some("wayland".into()),
                current_desktop: Some("KDE".into()),
                service_path: vec![self.root.clone()],
            }
        }
        fn executor(&self) -> Box<dyn Executor> {
            Box::new(FakeExecutor)
        }
        fn open_executable(&self) -> io::Result<File> {
            let file = File::open(&self.source)?;
            if self.replace_on_open {
                std::fs::rename(&self.source, self.root.join("opened-source"))?;
                std::fs::write(&self.source, "different")?;
            }
            Ok(file)
        }
        fn temp_dir(&self) -> PathBuf {
            self.root.clone()
        }
        fn paths(
            &self,
            config: Option<&std::ffi::OsStr>,
            home: Option<&std::ffi::OsStr>,
        ) -> io::Result<Paths> {
            let mut paths = Paths::from_environment(config, home)?;
            paths.binary = self.root.join("bin");
            paths.system = self.root.join("system.service");
            paths.session = self.root.join("session.service");
            paths.polkit = self.root.join("rule");
            Ok(paths)
        }
    }
    fn options(dry: bool) -> Options {
        Options {
            is_dry_run: dry,
            is_root_requested: false,
            is_verbose: false,
        }
    }
    fn host(root: &Path) -> FakeHost {
        FakeHost {
            root: root.into(),
            uid: 1000,
            euid: 1000,
            config: Some(root.as_os_str().into()),
            source: root.join("source"),
            replace_on_open: false,
        }
    }
    #[test]
    fn refuses_root_and_invalid_config_in_both_modes() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let mut host = host(root.path());
        for dry in [false, true] {
            for (uid, euid) in [(0, 1000), (1000, 0)] {
                host.uid = uid;
                host.euid = euid;
                assert!(prepare(&host, Operation::Install, options(dry)).is_err());
            }
            host.uid = 1000;
            host.euid = 1000;
            host.config = Some("relative".into());
            for operation in [Operation::Install, Operation::Uninstall] {
                let error = prepare(&host, operation, options(dry))
                    .err()
                    .unwrap()
                    .to_string();
                assert!(error.contains("existing absolute directory"));
                assert!(error.contains("relative"));
            }
        }
    }
    #[test]
    fn opened_source_survives_path_replacement_for_install_and_uninstall() {
        let root = tempfile::Builder::new()
            .prefix("entry fixture ")
            .tempdir_in("/tmp")
            .unwrap();
        let host = host(root.path());
        std::fs::write(&host.source, "original").unwrap();
        let mut prepared = prepare(&host, Operation::Install, options(false)).unwrap();
        std::fs::rename(&host.source, root.path().join("old")).unwrap();
        std::fs::write(&host.source, "replacement").unwrap();
        let binary = prepared
            .plan
            .steps
            .iter_mut()
            .find(|step| step.id == format!("create-{}", root.path().join("bin").display()))
            .unwrap();
        assert_eq!(
            binary.action.apply(&mut prepared.context).unwrap().status,
            Status::Ok
        );
        assert_eq!(
            std::fs::read_to_string(root.path().join("bin")).unwrap(),
            "original"
        );
        let mut source = File::open(root.path().join("old")).unwrap();
        let step =
            super::super::plan::remove_binary_step(&root.path().join("bin"), Ok(&mut source))
                .unwrap();
        assert_eq!(step.id, "remove-binary");
        let mut uninstall_host = host;
        uninstall_host.source = root.path().join("old");
        uninstall_host.replace_on_open = true;
        let uninstall = prepare(&uninstall_host, Operation::Uninstall, options(false)).unwrap();
        assert!(
            uninstall
                .plan
                .steps
                .iter()
                .any(|step| step.id == "remove-binary")
        );
        assert!(
            SystemHost
                .open_executable()
                .unwrap()
                .metadata()
                .unwrap()
                .is_file()
        );
    }

    #[test]
    fn console_execution_connects_summary_and_startup_diagnostics() {
        use super::super::execution::run_console;
        use crate::installer::framework::{Mode, report::ConsoleReport};
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let host = host(root.path());
        let lock = root.path().join("lock");
        std::fs::write(&lock, "").unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        {
            let mut report = ConsoleReport::new(Mode::Apply, &mut stdout, &mut stderr, None, false);
            assert!(run_console(
                &host,
                Operation::Uninstall,
                options(false),
                &mut report,
                &lock
            ));
        }
        assert!(
            String::from_utf8(stdout)
                .unwrap()
                .contains("\n\nUninstall complete.")
        );
        std::fs::write(root.path().join("bin"), "installed").unwrap();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        {
            let mut report =
                ConsoleReport::new(Mode::DryRun, &mut stdout, &mut stderr, None, false);
            assert!(!run_console(
                &host,
                Operation::Uninstall,
                options(true),
                &mut report,
                &lock
            ));
        }
        assert!(
            String::from_utf8(stdout)
                .unwrap()
                .contains("Start installer ... [FAILED]")
        );
        assert!(
            String::from_utf8(stderr)
                .unwrap()
                .contains("Could not read the running binary")
        );
    }
}
