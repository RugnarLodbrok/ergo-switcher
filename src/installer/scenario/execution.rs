use std::fs::File;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::entry::{Host, Validated, prepare_validated, validate};
use crate::installer::cli::{Operation, Options};
use crate::installer::framework::{Mode, Report, Runner};
use nix::fcntl::{Flock, FlockArg};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static SIGNAL_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MESSAGE: &[u8] = b"Interrupted\n";

extern "C" fn interrupt(_: i32) {
    #[cfg(test)]
    SIGNAL_COUNT.fetch_add(1, Ordering::Relaxed);
    if !INTERRUPTED.swap(true, Ordering::Relaxed) {
        unsafe {
            nix::libc::write(
                nix::libc::STDERR_FILENO,
                MESSAGE.as_ptr().cast(),
                MESSAGE.len(),
            );
        }
    }
}

struct InterruptHandler {
    old: SigAction,
}
impl InterruptHandler {
    fn install() -> io::Result<Self> {
        INTERRUPTED.store(false, Ordering::Relaxed);
        #[cfg(test)]
        SIGNAL_COUNT.store(0, Ordering::Relaxed);
        let action = SigAction::new(
            SigHandler::Handler(interrupt),
            SaFlags::SA_RESTART,
            SigSet::empty(),
        );
        let old = unsafe { sigaction(Signal::SIGINT, &action) }.map_err(io::Error::other)?;
        Ok(Self { old })
    }
}
impl Drop for InterruptHandler {
    fn drop(&mut self) {
        let _ = unsafe { sigaction(Signal::SIGINT, &self.old) };
    }
}

struct ExecutionScope {
    _lock: Flock<File>,
    _handler: InterruptHandler,
}
impl ExecutionScope {
    fn acquire(path: &Path) -> io::Result<Self> {
        let handler = InterruptHandler::install()?;
        let file = File::open(path)?;
        let lock = Flock::lock(file, FlockArg::LockExclusiveNonblock).map_err(|(_, error)| {
            io::Error::other(format!("Cannot acquire installer lock: {error}"))
        })?;
        Ok(Self {
            _lock: lock,
            _handler: handler,
        })
    }
}

pub fn run(
    host: &dyn Host,
    operation: Operation,
    options: Options,
    report: &mut dyn Report,
    lock_path: &Path,
) -> io::Result<bool> {
    let validated = validate(host)?;
    run_validated(
        host, operation, options, report, lock_path, validated, false,
    )
}

pub fn run_console(
    host: &dyn Host,
    operation: Operation,
    options: Options,
    report: &mut crate::installer::framework::report::ConsoleReport<'_>,
    lock_path: &Path,
) -> bool {
    let result = validate(host).and_then(|validated| {
        report.configure(
            operation,
            validated.paths.clone(),
            std::env::current_dir().ok(),
        );
        run_validated(host, operation, options, report, lock_path, validated, true)
    });
    match result {
        Ok(success) => success,
        Err(error) => {
            report.startup_error(&error);
            false
        }
    }
}

fn run_validated(
    host: &dyn Host,
    operation: Operation,
    options: Options,
    report: &mut dyn Report,
    lock_path: &Path,
    validated: Validated,
    is_reporting_startup: bool,
) -> io::Result<bool> {
    let scope = if options.is_dry_run {
        None
    } else {
        match ExecutionScope::acquire(lock_path) {
            Ok(scope) => Some(scope),
            Err(error) if is_reporting_startup => {
                report.startup_error(&error);
                return Ok(false);
            }
            Err(error) => return Err(error),
        }
    };
    let mut prepared = match prepare_validated(host, operation, options, validated) {
        Ok(prepared) => prepared,
        Err(error) if is_reporting_startup => {
            report.startup_error(&error);
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let mode = if options.is_dry_run {
        Mode::DryRun
    } else {
        Mode::Apply
    };
    let result = Runner {
        is_verbose: options.is_verbose,
    }
    .run(
        &mut prepared.plan,
        &mut prepared.context,
        mode,
        report,
        &|| INTERRUPTED.load(Ordering::Relaxed),
    );
    drop(scope);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::framework::{Executor, Outcome, ProcessExecutor, Step};
    use crate::installer::scenario::plan::Environment;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    use std::cell::Cell;
    use std::ffi::OsString;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    fn current_handler() -> usize {
        let mut action = std::mem::MaybeUninit::<nix::libc::sigaction>::uninit();
        assert_eq!(
            unsafe {
                nix::libc::sigaction(nix::libc::SIGINT, std::ptr::null(), action.as_mut_ptr())
            },
            0
        );
        unsafe { action.assume_init() }.sa_sigaction
    }

    struct HostProbe(Cell<usize>, OsString);
    impl Host for HostProbe {
        fn uids(&self) -> (u32, u32) {
            self.0.set(self.0.get() + 1);
            (1000, 1000)
        }
        fn user(&self, _: u32) -> io::Result<String> {
            Ok("user".into())
        }
        fn config_home(&self) -> Option<OsString> {
            Some(self.1.clone())
        }
        fn home(&self) -> Option<OsString> {
            None
        }
        fn environment(&self) -> Environment {
            unreachable!()
        }
        fn executor(&self) -> Box<dyn Executor> {
            Box::new(ProcessExecutor)
        }
        fn open_executable(&self) -> io::Result<File> {
            Err(io::Error::other("open attempted"))
        }
        fn temp_dir(&self) -> PathBuf {
            "/tmp".into()
        }
    }
    struct Quiet;
    impl Report for Quiet {
        fn step(&mut self, _: &Step, _: &Outcome) {}
        fn undo(&mut self, _: &Step, _: &Outcome) {}
        fn finish(&mut self, _: bool) {}
    }
    fn options(dry: bool) -> Options {
        Options {
            is_dry_run: dry,
            is_root_requested: false,
            is_verbose: false,
        }
    }

    struct PausedAction {
        root: PathBuf,
        is_uninstall: bool,
    }
    impl crate::installer::framework::ActionLogic for PausedAction {
        fn dry_run(&mut self, _: &mut crate::installer::framework::Context) -> io::Result<Outcome> {
            unreachable!()
        }
        fn apply_impl(
            &mut self,
            ctx: &mut crate::installer::framework::Context,
        ) -> io::Result<Outcome> {
            if self.is_uninstall {
                std::fs::remove_file(self.root.join("target"))?;
            } else {
                std::fs::write(self.root.join("target"), "created")?;
            }
            println!("PHASE_APPLY");
            std::io::stdout().flush()?;
            wait_for(ctx, &self.root.join("continue-apply"))?;
            Ok(Outcome {
                status: crate::installer::framework::Status::Ok,
                message: None,
            })
        }
        fn undo(
            &mut self,
            ctx: &mut crate::installer::framework::Context,
        ) -> io::Result<Vec<Outcome>> {
            println!("PHASE_UNDO");
            std::io::stdout().flush()?;
            wait_for(ctx, &self.root.join("continue-undo"))?;
            std::fs::remove_file(self.root.join("target"))?;
            Ok(vec![Outcome {
                status: crate::installer::framework::Status::Ok,
                message: None,
            }])
        }
    }
    fn wait_for(ctx: &mut crate::installer::framework::Context, marker: &Path) -> io::Result<()> {
        let args = vec![
            "sh".into(),
            "-c".into(),
            ": > \"$2\"; while [ ! -e \"$1\" ]; do sleep 0.02; done".into(),
            "sh".into(),
            marker.as_os_str().into(),
            marker.with_extension("ready").into_os_string(),
        ];
        let output = ctx.executor.run(&args, false)?;
        if output.return_code != Some(0) {
            return Err(io::Error::other("waiting child failed"));
        }
        Ok(())
    }
    struct Later(PathBuf);
    impl crate::installer::framework::ActionReadOnly for Later {
        fn check(&mut self, _: &mut crate::installer::framework::Context) -> io::Result<Outcome> {
            std::fs::write(&self.0, "ran")?;
            Ok(Outcome {
                status: crate::installer::framework::Status::Ok,
                message: None,
            })
        }
    }
    fn run_interrupted_fixture(lock: &Path, mode: &str) {
        use crate::installer::framework::{Action, Context, Plan, StepExecutor};
        let root = lock.parent().unwrap();
        let is_uninstall = mode == "uninstall";
        if is_uninstall {
            std::fs::write(root.join("target"), "existing").unwrap();
        }
        let scope = ExecutionScope::acquire(lock).unwrap();
        let mut plan = Plan {
            steps: vec![
                Step::new(
                    "mutation",
                    "Mutation",
                    Action::new(Box::new(PausedAction {
                        root: root.into(),
                        is_uninstall,
                    })),
                ),
                Step::new(
                    "later",
                    "Later",
                    Action::new(Box::new(Later(root.join("later")))),
                ),
            ],
            rollback_on_failure: !is_uninstall,
            rollback_finalizers: vec![],
        };
        let mut ctx = Context {
            executor: StepExecutor::new(Box::new(ProcessExecutor)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: root.into(),
            effective_uid: 1000,
        };
        assert!(
            !Runner::default().run(&mut plan, &mut ctx, Mode::Apply, &mut Quiet, &|| {
                INTERRUPTED.load(Ordering::Relaxed)
            })
        );
        assert!(!root.join("target").exists());
        assert!(!root.join("later").exists());
        if !is_uninstall {
            wait_for_signals(2);
        }
        drop(scope);
    }

    fn wait_for_signals(count: usize) {
        for _ in 0..500 {
            if SIGNAL_COUNT.load(Ordering::Relaxed) >= count {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Timed out waiting for {count} signals");
    }

    #[test]
    fn child_scope() {
        let Ok(path) = std::env::var("INSTALLER_TEST_LOCK") else {
            return;
        };
        let mode = std::env::var("INSTALLER_TEST_MODE").unwrap();
        let old = current_handler();
        if mode == "conflict" {
            let host = HostProbe(
                Cell::new(0),
                Path::new(&path).parent().unwrap().as_os_str().into(),
            );
            let error = run(
                &host,
                Operation::Install,
                options(false),
                &mut Quiet,
                Path::new(&path),
            )
            .unwrap_err();
            assert!(error.to_string().contains("installer lock"));
            assert_eq!(host.0.get(), 1);
        } else if mode == "prepare-failure" {
            let host = HostProbe(
                Cell::new(0),
                Path::new(&path).parent().unwrap().as_os_str().into(),
            );
            let error = run(
                &host,
                Operation::Install,
                options(false),
                &mut Quiet,
                Path::new(&path),
            )
            .unwrap_err();
            assert!(error.to_string().contains("open attempted"));
            assert_eq!(old, current_handler());
            drop(ExecutionScope::acquire(Path::new(&path)).unwrap());
        } else if mode == "report-lock" {
            check_error_report_lock(Path::new(&path));
        } else if mode == "terminal" {
            let _scope = ExecutionScope::acquire(Path::new(&path)).unwrap();
            struct TerminalAuth;
            impl Executor for TerminalAuth {
                fn run(
                    &mut self,
                    _: &[OsString],
                    _: bool,
                ) -> io::Result<crate::installer::framework::CommandOutput> {
                    unreachable!()
                }
                fn authenticate(&mut self) -> io::Result<bool> {
                    Ok(unsafe {
                        nix::libc::isatty(0) == 1 && nix::libc::tcgetpgrp(0) == nix::libc::getpgrp()
                    })
                }
            }
            let mut executor =
                crate::installer::framework::StepExecutor::new(Box::new(TerminalAuth));
            assert!(executor.authenticate().unwrap());
        } else if mode == "rollback" || mode == "uninstall" {
            run_interrupted_fixture(Path::new(&path), &mode);
        } else {
            let scope = ExecutionScope::acquire(Path::new(&path)).unwrap();
            println!("SCOPE_READY");
            std::io::stdout().flush().unwrap();
            let mut input = String::new();
            std::io::stdin().read_line(&mut input).unwrap();
            if mode == "interrupt" {
                wait_for_signals(2);
            }
            assert_eq!(INTERRUPTED.load(Ordering::Relaxed), mode == "interrupt");
            drop(scope);
        }
        assert_eq!(old, current_handler());
    }

    #[test]
    fn dry_run_does_not_acquire_lock_or_change_handler() {
        let host = HostProbe(Cell::new(0), "relative".into());
        let old = current_handler();
        let error = run(
            &host,
            Operation::Install,
            options(true),
            &mut Quiet,
            Path::new("/does-not-exist"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("relative"));
        assert_eq!(host.0.get(), 1);
        assert_eq!(old, current_handler());
    }

    fn check_error_report_lock(lock: &Path) {
        struct CheckLock<'a> {
            path: &'a Path,
            observed: bool,
        }
        impl Write for CheckLock<'_> {
            fn write(&mut self, data: &[u8]) -> io::Result<usize> {
                let file = File::open(self.path)?;
                self.observed |= Flock::lock(file, FlockArg::LockExclusiveNonblock).is_err();
                Ok(data.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let host = HostProbe(Cell::new(0), lock.parent().unwrap().as_os_str().into());
        let mut stdout = CheckLock {
            path: lock,
            observed: false,
        };
        let mut stderr = Vec::new();
        let mut report = crate::installer::framework::report::ConsoleReport::new(
            Mode::Apply,
            &mut stdout,
            &mut stderr,
            None,
            false,
        );
        assert!(!run_console(
            &host,
            Operation::Install,
            options(false),
            &mut report,
            lock
        ));
        assert!(stdout.observed);
    }

    fn child(path: &Path, mode: &str) -> std::process::Child {
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "installer::scenario::execution::tests::child_scope",
                "--nocapture",
            ])
            .env("INSTALLER_TEST_LOCK", path)
            .env("INSTALLER_TEST_MODE", mode)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }
    fn ready(child: &mut std::process::Child) -> BufReader<std::process::ChildStdout> {
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        wait_line(&mut reader, "SCOPE_READY");
        reader
    }
    fn wait_line(reader: &mut BufReader<std::process::ChildStdout>, marker: &str) {
        let mut line = String::new();
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line.contains(marker) {
                break;
            }
        }
    }
    fn wait_child_ready(marker: &Path) {
        for _ in 0..500 {
            if marker.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Child command did not become ready: {}", marker.display());
    }
    #[test]
    fn flock_conflict_releases_and_interrupt_handler_is_restored() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let lock = root.path().join("lock");
        std::fs::write(&lock, "").unwrap();
        let mut holder = child(&lock, "interrupt");
        let _holder_stdout = ready(&mut holder);
        let conflict = child(&lock, "conflict").wait_with_output().unwrap();
        assert!(
            conflict.status.success(),
            "{}",
            String::from_utf8_lossy(&conflict.stderr)
        );
        kill(Pid::from_raw(holder.id() as i32), Signal::SIGINT).unwrap();
        let mut interrupted = BufReader::new(holder.stderr.take().unwrap());
        let mut message = String::new();
        interrupted.read_line(&mut message).unwrap();
        assert_eq!(message, "Interrupted\n");
        kill(Pid::from_raw(holder.id() as i32), Signal::SIGINT).unwrap();
        holder.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
        let result = holder.wait_with_output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let mut next = child(&lock, "normal");
        let _next_stdout = ready(&mut next);
        next.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
        assert!(next.wait_with_output().unwrap().status.success());
        let failed = child(&lock, "prepare-failure").wait_with_output().unwrap();
        assert!(
            failed.status.success(),
            "{}",
            String::from_utf8_lossy(&failed.stderr)
        );
        let report_lock = child(&lock, "report-lock").wait_with_output().unwrap();
        assert!(
            report_lock.status.success(),
            "{}",
            String::from_utf8_lossy(&report_lock.stderr)
        );
    }

    #[test]
    fn interrupt_waits_for_child_and_finishes_rollback_or_uninstall() {
        for mode in ["rollback", "uninstall"] {
            let root = tempfile::tempdir_in("/tmp").unwrap();
            let lock = root.path().join("lock");
            std::fs::write(&lock, "").unwrap();
            let mut process = child(&lock, mode);
            let mut output = BufReader::new(process.stdout.take().unwrap());
            wait_line(&mut output, "PHASE_APPLY");
            wait_child_ready(&root.path().join("continue-apply.ready"));
            nix::sys::signal::killpg(Pid::from_raw(process.id() as i32), Signal::SIGINT).unwrap();
            let mut interrupted = BufReader::new(process.stderr.take().unwrap());
            let mut message = String::new();
            interrupted.read_line(&mut message).unwrap();
            assert_eq!(message, "Interrupted\n");
            std::fs::write(root.path().join("continue-apply"), "").unwrap();
            if mode == "rollback" {
                wait_line(&mut output, "PHASE_UNDO");
                wait_child_ready(&root.path().join("continue-undo.ready"));
                nix::sys::signal::killpg(Pid::from_raw(process.id() as i32), Signal::SIGINT)
                    .unwrap();
                std::fs::write(root.path().join("continue-undo"), "").unwrap();
            }
            let result = process.wait_with_output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert!(!root.path().join("target").exists());
            assert!(!root.path().join("later").exists());
        }
    }

    #[test]
    fn interactive_authentication_keeps_foreground_terminal() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        let lock = root.path().join("lock");
        std::fs::write(&lock, "").unwrap();
        let pty = nix::pty::openpty(None, None).unwrap();
        let slave = File::from(pty.slave);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "installer::scenario::execution::tests::child_scope",
                "--nocapture",
            ])
            .env("INSTALLER_TEST_LOCK", &lock)
            .env("INSTALLER_TEST_MODE", "terminal")
            .stdin(Stdio::from(slave))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        unsafe {
            command.pre_exec(|| {
                if nix::libc::setsid() == -1 || nix::libc::ioctl(0, nix::libc::TIOCSCTTY, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let result = command.spawn().unwrap().wait_with_output().unwrap();
        drop(pty.master);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }
}
