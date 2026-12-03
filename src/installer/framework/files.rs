use std::ffi::OsString;
use std::io;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{ActionLogic, Context, Executor, Outcome, Privilege, Status};

const PATH_ABSENT: i32 = 3;
const EXISTS: &str = "if [ -e \"$1\" ] || [ -L \"$1\" ]; then exit 0; else exit 3; fi";
const ACCESS_PARENT: &str = "test -d \"$1\" && test -w \"$1\" && test -x \"$1\"";
const REMOVE_DIRECTORY: &str =
    "if [ -d \"$1\" ] && [ ! -L \"$1\" ]; then rmdir --ignore-fail-on-non-empty -- \"$1\"; fi";

fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn next_parent(path: &Path) -> io::Result<&Path> {
    match path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) if parent != path => Ok(parent),
        _ if path != Path::new(".") && !path.is_absolute() => Ok(Path::new(".")),
        _ => Err(io::Error::other(format!(
            "No accessible parent directory for {}",
            path.display()
        ))),
    }
}

fn shell(
    ctx: &mut Context,
    script: &str,
    path: &Path,
    is_root: bool,
) -> io::Result<super::CommandOutput> {
    let argv = vec![
        OsString::from("sh"),
        OsString::from("-c"),
        OsString::from(script),
        OsString::from("sh"),
        path.as_os_str().to_owned(),
    ];
    ctx.executor.run(&argv, is_root)
}

pub(crate) fn exists(ctx: &mut Context, path: &Path, is_root: bool) -> io::Result<bool> {
    if !is_root {
        return match path.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        };
    }
    let output = shell(ctx, EXISTS, path, true)?;
    match output.return_code {
        Some(0) => Ok(true),
        Some(PATH_ABSENT) if output.stderr.is_empty() => {
            ctx.executor.set_command_status(&output, Status::MissingOk);
            Ok(false)
        }
        _ => Err(io::Error::other(format!(
            "Cannot inspect {}",
            path.display()
        ))),
    }
}

pub struct CheckDestination {
    pub path: PathBuf,
    pub privilege: Privilege,
}

impl CheckDestination {
    fn check(&self, ctx: &mut Context, can_defer_root: bool) -> io::Result<Outcome> {
        let is_root = self.privilege.use_root(ctx) && !can_defer_root;
        let is_present = match exists(ctx, &self.path, is_root) {
            Err(error) if can_defer_root && error.kind() == io::ErrorKind::PermissionDenied => {
                return Ok(Outcome {
                    status: Status::NeedRoot,
                    message: None,
                });
            }
            result => result?,
        };
        if is_present {
            Ok(Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "Installation path already exists: {}",
                    self.path.display()
                )),
            })
        } else {
            Ok(Outcome {
                status: Status::Ok,
                message: None,
            })
        }
    }
}

impl ActionLogic for CheckDestination {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(
            ctx,
            self.privilege != Privilege::User && !ctx.is_root_available,
        )
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx, false)
    }
}

pub enum Source {
    Text(String),
    Prepared(Box<dyn Fn(&Context) -> io::Result<String>>),
    RunningExecutable,
}

pub enum Change {
    Create {
        path: PathBuf,
        source: Source,
        mode: u32,
    },
    Remove {
        path: PathBuf,
    },
}

pub struct File {
    pub change: Change,
    pub privilege: Privilege,
    created_file: bool,
    created_directories: Vec<PathBuf>,
    prepared_text: Option<String>,
}

impl File {
    pub fn new(change: Change, privilege: Privilege) -> Self {
        Self {
            change,
            privilege,
            created_file: false,
            created_directories: Vec::new(),
            prepared_text: None,
        }
    }

    fn path(&self) -> &Path {
        match &self.change {
            Change::Create { path, .. } | Change::Remove { path } => path,
        }
    }

    fn check(&self, ctx: &mut Context) -> io::Result<Outcome> {
        let path = self.path();
        let needs_root = self.privilege == Privilege::Root && !ctx.is_root_available;
        let is_root = self.privilege.use_root(ctx) && !needs_root;
        if matches!(self.change, Change::Remove { .. }) {
            match exists(ctx, path, is_root) {
                Ok(false) => {
                    return Ok(Outcome {
                        status: Status::Ok,
                        message: None,
                    });
                }
                Err(error) if needs_root && error.kind() == io::ErrorKind::PermissionDenied => {
                    return Ok(Outcome {
                        status: Status::NeedRoot,
                        message: None,
                    });
                }
                Err(error) => return Err(error),
                Ok(true) => {}
            }
        }
        if needs_root {
            return Ok(Outcome {
                status: Status::NeedRoot,
                message: None,
            });
        }
        let mut parent = parent_of(path);
        if matches!(self.change, Change::Create { .. }) {
            while !exists(ctx, parent, is_root)? {
                parent = next_parent(parent)?;
            }
        }
        if shell(ctx, ACCESS_PARENT, parent, is_root)?.return_code != Some(0) {
            return Err(io::Error::other(format!(
                "Cannot write or search directory {}",
                parent.display()
            )));
        }
        if matches!(self.change, Change::Remove { .. }) {
            self.check_removable(ctx, path, is_root)?;
        }
        Ok(Outcome {
            status: Status::Checked,
            message: None,
        })
    }

    fn check_removable(&self, ctx: &mut Context, path: &Path, is_root: bool) -> io::Result<()> {
        if is_root {
            let output = shell(ctx, "test ! -d \"$1\" || test -L \"$1\"", path, true)?;
            if output.return_code != Some(0) {
                return Err(io::Error::other(format!(
                    "Cannot remove {} as a file",
                    path.display()
                )));
            }
            return Ok(());
        }
        let entry = path.symlink_metadata()?;
        if entry.is_dir() {
            return Err(io::Error::other(format!(
                "Cannot remove {} as a file: it is a directory",
                path.display()
            )));
        }
        let parent = parent_of(path).metadata()?;
        let uid = ctx.effective_uid;
        if parent.mode() & 0o1000 != 0 && uid != 0 && uid != parent.uid() && uid != entry.uid() {
            return Err(io::Error::other(format!(
                "Cannot remove {}: sticky directory",
                path.display()
            )));
        }
        Ok(())
    }

    fn command(ctx: &mut Context, args: Vec<OsString>, is_root: bool) -> io::Result<Outcome> {
        let output = ctx.executor.run(&args, is_root)?;
        if output.return_code == Some(0) {
            Ok(Outcome {
                status: Status::Ok,
                message: None,
            })
        } else {
            Ok(Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "Command failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                )),
            })
        }
    }

    fn create(
        &mut self,
        ctx: &mut Context,
        path: PathBuf,
        source: Vec<u8>,
        mode: u32,
        is_root: bool,
    ) -> io::Result<Outcome> {
        let mut staging = tempfile::Builder::new()
            .prefix("ergo-installer-")
            .tempfile_in(&ctx.temp_dir)?;
        staging.write_all(&source)?;
        staging.flush()?;
        let mut missing = Vec::new();
        let mut parent = parent_of(&path);
        while !exists(ctx, parent, is_root)? {
            missing.push(parent.to_path_buf());
            parent = next_parent(parent)?;
        }
        self.created_directories.extend(missing.into_iter().rev());
        self.created_file = true;
        let mut args: Vec<OsString> = vec![
            "install".into(),
            "-D".into(),
            "-T".into(),
            "-m".into(),
            format!("{mode:04o}").into(),
        ];
        if is_root {
            args.extend(["-o", "root", "-g", "root"].map(OsString::from));
        }
        args.extend([
            OsString::from("--"),
            staging.path().as_os_str().to_owned(),
            path.into_os_string(),
        ]);
        Self::command(ctx, args, is_root)
    }
}

impl ActionLogic for File {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx)
    }

    fn file_content(&self, ctx: &Context) -> Option<super::FileContent> {
        match &self.change {
            Change::Create {
                path,
                source: Source::Text(text),
                ..
            } => Some(super::FileContent {
                path: path.clone(),
                text: text.clone(),
            }),
            Change::Create {
                path,
                source: Source::Prepared(prepare),
                ..
            } => {
                let text = self.prepared_text.clone().or_else(|| prepare(ctx).ok())?;
                Some(super::FileContent {
                    path: path.clone(),
                    text,
                })
            }
            _ => None,
        }
    }

    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        let path = self.path().to_path_buf();
        let is_root = self.privilege.use_root(ctx);
        let is_present = exists(ctx, &path, is_root)?;
        match &self.change {
            Change::Remove { .. } if !is_present => Ok(Outcome {
                status: Status::Ok,
                message: None,
            }),
            Change::Remove { .. } => Self::command(
                ctx,
                vec!["rm".into(), "-f".into(), "--".into(), path.into_os_string()],
                is_root,
            ),
            Change::Create { .. } if is_present => Ok(Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "Installation path already exists: {}",
                    path.display()
                )),
            }),
            Change::Create { source, mode, .. } => {
                let source = match source {
                    Source::Text(text) => text.as_bytes().to_vec(),
                    Source::Prepared(prepare) => {
                        let text = prepare(ctx)?;
                        self.prepared_text = Some(text.clone());
                        text.into_bytes()
                    }
                    Source::RunningExecutable => {
                        let executable = ctx
                            .executable
                            .as_mut()
                            .ok_or_else(|| io::Error::other("The executable is required"))?;
                        executable.seek(SeekFrom::Start(0))?;
                        let mut bytes = Vec::new();
                        executable.read_to_end(&mut bytes)?;
                        bytes
                    }
                };
                let mode = *mode;
                self.create(ctx, path, source, mode, is_root)
            }
        }
    }

    fn undo(&mut self, ctx: &mut Context) -> io::Result<Vec<Outcome>> {
        let is_root = self.privilege.use_root(ctx);
        let mut outcomes = Vec::new();
        if self.created_file {
            outcomes.push(
                Self::command(
                    ctx,
                    vec![
                        "rm".into(),
                        "-f".into(),
                        "--".into(),
                        self.path().as_os_str().to_owned(),
                    ],
                    is_root,
                )
                .unwrap_or_else(|error| Outcome {
                    status: Status::Failed,
                    message: Some(error.to_string()),
                }),
            );
        }
        for directory in self.created_directories.iter().rev() {
            let result = shell(ctx, REMOVE_DIRECTORY, directory, is_root)
                .map(|output| Outcome {
                    status: if output.return_code == Some(0) {
                        Status::Ok
                    } else {
                        Status::Failed
                    },
                    message: None,
                })
                .unwrap_or_else(|error| Outcome {
                    status: Status::Failed,
                    message: Some(error.to_string()),
                });
            outcomes.push(result);
        }
        Ok(outcomes)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Action, ProcessExecutor, StepExecutor};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct PartialInstallExecutor;
    impl Executor for PartialInstallExecutor {
        fn run(
            &mut self,
            argv: &[OsString],
            is_root: bool,
        ) -> io::Result<super::super::CommandOutput> {
            if argv.first().is_some_and(|arg| arg == "install") {
                std::fs::create_dir_all(Path::new(argv.last().unwrap()).parent().unwrap())?;
                std::fs::write(Path::new(argv.last().unwrap()), "partial")?;
                return Ok(super::super::CommandOutput::new(
                    Some(1),
                    vec![],
                    b"write failed".to_vec(),
                ));
            }
            ProcessExecutor.run(argv, is_root)
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            unreachable!()
        }
    }

    struct DeniedAccessExecutor(PathBuf);
    impl Executor for DeniedAccessExecutor {
        fn run(
            &mut self,
            argv: &[OsString],
            _is_root: bool,
        ) -> io::Result<super::super::CommandOutput> {
            assert_eq!(argv[2], ACCESS_PARENT);
            assert_eq!(argv[4], self.0.as_os_str());
            assert!(ACCESS_PARENT.contains("test -w"));
            assert!(ACCESS_PARENT.contains("test -x"));
            Ok(super::super::CommandOutput::new(Some(1), vec![], vec![]))
        }
        fn authenticate(&mut self) -> io::Result<bool> {
            unreachable!()
        }
    }

    fn context(path: &Path) -> Context {
        Context {
            executor: StepExecutor::new(Box::new(ProcessExecutor)),
            is_root_requested: false,
            is_root_available: false,
            executable: None,
            temp_dir: path.to_path_buf(),
            effective_uid: nix::unistd::geteuid().as_raw(),
        }
    }

    fn create(path: &Path) -> Action {
        Action::new(Box::new(File::new(
            Change::Create {
                path: path.into(),
                source: Source::Text("contents".into()),
                mode: 0o640,
            },
            Privilege::User,
        )))
    }

    #[test]
    fn preview_matches_written_prepared_text() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("file");
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let counter = count.clone();
        let mut action = File::new(
            Change::Create {
                path: path.clone(),
                source: Source::Prepared(Box::new(move |_| {
                    counter.set(counter.get() + 1);
                    Ok(format!("value {}", counter.get()))
                })),
                mode: 0o600,
            },
            Privilege::User,
        );
        let mut ctx = context(fixture.path());
        assert_eq!(action.apply_impl(&mut ctx).unwrap().status, Status::Ok);
        assert_eq!(
            action.file_content(&ctx).unwrap().text,
            std::fs::read_to_string(path).unwrap()
        );
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn occupied_symlink_and_independent_permission_check() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("file");
        std::os::unix::fs::symlink("missing", &path).unwrap();
        let mut ctx = context(fixture.path());
        let mut destination = Action::new(Box::new(CheckDestination {
            path: path.clone(),
            privilege: Privilege::User,
        }));
        assert_eq!(
            destination.dry_run(&mut ctx).unwrap().status,
            Status::Failed
        );
        assert_eq!(
            create(&path).dry_run(&mut ctx).unwrap().status,
            Status::Checked
        );
        let file = File::new(
            Change::Create {
                path,
                source: Source::Text("preview".into()),
                mode: 0o600,
            },
            Privilege::User,
        );
        assert_eq!(file.file_content(&ctx).unwrap().text, "preview");
    }

    #[test]
    fn rollback_removes_created_file_and_empty_directories_only() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("new/nested/file");
        let mut ctx = context(fixture.path());
        let mut action = create(&path);
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Checked);
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Ok);
        assert_eq!(std::fs::read(&path).unwrap(), b"contents");
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        std::fs::write(fixture.path().join("new/keep"), "data").unwrap();
        assert!(
            action
                .undo(&mut ctx)
                .unwrap()
                .iter()
                .all(|outcome| outcome.status == Status::Ok)
        );
        assert!(!path.exists());
        assert!(!fixture.path().join("new/nested").exists());
        assert!(fixture.path().join("new/keep").exists());
    }

    #[test]
    fn rollback_keeps_preexisting_empty_parent() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let parent = fixture.path().join("existing");
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("new/file");
        let mut ctx = context(fixture.path());
        let mut action = create(&path);
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Ok);
        assert!(
            action
                .undo(&mut ctx)
                .unwrap()
                .iter()
                .all(|outcome| outcome.status == Status::Ok)
        );
        assert!(parent.is_dir());
        assert!(!parent.join("new").exists());
    }

    #[test]
    fn dry_run_checks_removal_without_changing_file() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("file");
        std::fs::write(&path, "data").unwrap();
        let mut ctx = context(fixture.path());
        let mut action = Action::new(Box::new(File::new(
            Change::Remove { path: path.clone() },
            Privilege::User,
        )));
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Checked);
        assert_eq!(std::fs::read(path).unwrap(), b"data");
    }

    #[test]
    fn occupied_path_after_check_is_not_overwritten() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("file");
        let mut ctx = context(fixture.path());
        let mut destination = Action::new(Box::new(CheckDestination {
            path: path.clone(),
            privilege: Privilege::User,
        }));
        assert_eq!(destination.apply(&mut ctx).unwrap().status, Status::Ok);
        std::fs::write(&path, "existing").unwrap();
        let mut action = create(&path);
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Failed);
        assert_eq!(std::fs::read_to_string(path).unwrap(), "existing");
        assert!(action.undo(&mut ctx).unwrap().is_empty());
    }

    #[test]
    fn absent_root_file_is_confirmed_without_sudo() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let mut ctx = context(fixture.path());
        let path = fixture.path().join("missing");
        let mut action = Action::new(Box::new(File::new(
            Change::Remove { path },
            Privilege::Root,
        )));
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::Ok);
        assert!(ctx.executor.calls.is_empty());
    }

    #[test]
    fn existing_root_file_needs_authentication() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("file");
        std::fs::write(&path, "data").unwrap();
        let mut ctx = context(fixture.path());
        let mut action = Action::new(Box::new(File::new(
            Change::Remove { path },
            Privilege::Root,
        )));
        assert_eq!(action.dry_run(&mut ctx).unwrap().status, Status::NeedRoot);
        assert!(ctx.executor.calls.is_empty());
    }

    #[test]
    fn failed_partial_write_is_removed_with_created_directories() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("new/file");
        let mut ctx = context(fixture.path());
        ctx.executor = StepExecutor::new(Box::new(PartialInstallExecutor));
        let mut action = create(&path);
        assert_eq!(action.apply(&mut ctx).unwrap().status, Status::Failed);
        assert_eq!(std::fs::read(&path).unwrap(), b"partial");
        assert!(
            action
                .undo(&mut ctx)
                .unwrap()
                .iter()
                .all(|outcome| outcome.status == Status::Ok)
        );
        assert!(!fixture.path().join("new").exists());
    }

    #[test]
    fn dry_run_reports_denied_parent_access() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let path = fixture.path().join("new/file");
        let mut ctx = context(fixture.path());
        ctx.executor =
            StepExecutor::new(Box::new(DeniedAccessExecutor(fixture.path().to_path_buf())));
        assert!(
            create(&path)
                .dry_run(&mut ctx)
                .unwrap_err()
                .to_string()
                .contains(&fixture.path().display().to_string())
        );
    }

    #[test]
    fn parent_search_has_a_finite_root() {
        assert!(next_parent(Path::new("/")).is_err());
        assert!(next_parent(Path::new(".")).is_err());
        assert_eq!(next_parent(Path::new("relative")).unwrap(), Path::new("."));
    }

    #[test]
    fn dry_run_rejects_removal_from_sticky_directory_for_other_user() {
        let fixture = tempfile::tempdir_in("/tmp").unwrap();
        let directory = fixture.path().join("sticky");
        std::fs::create_dir(&directory).unwrap();
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o1777)).unwrap();
        let path = directory.join("file");
        std::fs::write(&path, "data").unwrap();
        let mut ctx = context(fixture.path());
        ctx.effective_uid = directory.metadata().unwrap().uid().wrapping_add(1).max(1);
        let mut action = Action::new(Box::new(File::new(
            Change::Remove { path },
            Privilege::User,
        )));
        assert!(
            action
                .dry_run(&mut ctx)
                .unwrap_err()
                .to_string()
                .contains("sticky")
        );
    }
}
