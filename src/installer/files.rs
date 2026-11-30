use std::{
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use nix::{
    libc,
    unistd::{User, geteuid},
};

use super::{
    command::{Call, Executor, Response},
    context::{Component, open_regular},
};

pub(super) fn remove(path: &Path, is_privileged: bool) -> Call {
    with_privilege(Call::new("rm", ["-f", "--"]).arg(path), is_privileged)
}

pub(super) fn copy(component: Component, source: &Path, destination: &Path) -> Call {
    let mode = if matches!(component, Component::Binary) {
        "0755"
    } else {
        "0644"
    };
    let mut call = Call::new("install", ["-D", "-m", mode]);
    if component.is_privileged() {
        call = call.arg("-o").arg("root").arg("-g").arg("root");
    }
    with_privilege(
        call.arg("--").arg(source).arg(destination),
        component.is_privileged(),
    )
}

fn with_privilege(call: Call, is_privileged: bool) -> Call {
    if is_privileged { call.sudo() } else { call }
}

pub(super) fn exists(
    executor: &dyn Executor,
    path: &Path,
    is_privileged: bool,
) -> io::Result<bool> {
    if !is_privileged {
        return match path.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(path_error("check", path, error)),
        };
    }

    let call = Call::new(
        "sh",
        [
            "-c",
            "if [ -e \"$1\" ] || [ -L \"$1\" ]; then exit 0; else exit 3; fi",
            "sh",
        ],
    )
    .arg(path)
    .sudo();
    let response = executor
        .run(&call)
        .map_err(|error| path_error("check", path, error))?;
    match response.code {
        Some(0) => Ok(true),
        Some(3) if response.stderr.is_empty() => Ok(false),
        _ => Err(io::Error::other(format!(
            "Cannot check {}: {}",
            path.display(),
            response.check().unwrap_err()
        ))),
    }
}

pub(super) fn inspect_parent(
    executor: &dyn Executor,
    path: &Path,
    is_privileged: bool,
    is_creating: bool,
) -> Result<(), String> {
    let parent = find_parent(executor, path, is_privileged, is_creating)?;
    let call = with_privilege(
        Call::new(
            "sh",
            [
                "-c",
                "test -d \"$1\" && test -x \"$1\" && test -w \"$1\"",
                "sh",
            ],
        )
        .arg(&parent),
        is_privileged,
    );
    let response = run(executor, &call)?;
    response.check().map_err(|error| {
        format!(
            "Cannot write or search directory {}: {error}",
            parent.display()
        )
    })?;
    if !is_creating {
        check_removable(executor, path, &parent, is_privileged)?;
    }
    Ok(())
}

fn check_removable(
    executor: &dyn Executor,
    path: &Path,
    parent: &Path,
    is_privileged: bool,
) -> Result<(), String> {
    if is_privileged {
        let call = Call::new("sh", ["-c", "test ! -d \"$1\" || test -L \"$1\"", "sh"])
            .arg(path)
            .sudo();
        return run(executor, &call)?
            .check()
            .map_err(|reason| format!("Cannot remove {} as a file: {reason}", path.display()));
    }
    let entry = path
        .symlink_metadata()
        .map_err(|reason| format!("Cannot inspect {}: {reason}", path.display()))?;
    if entry.is_dir() {
        return Err(format!(
            "Cannot remove {} as a file: it is a directory",
            path.display()
        ));
    }
    let parent_metadata = parent
        .metadata()
        .map_err(|reason| format!("Cannot inspect {}: {reason}", parent.display()))?;
    let uid = geteuid().as_raw();
    if parent_metadata.mode() & libc::S_ISVTX != 0
        && uid != entry.uid()
        && uid != parent_metadata.uid()
        && uid != 0
    {
        return Err(format!(
            "Cannot remove {}: sticky directory {}",
            path.display(),
            parent.display()
        ));
    }
    Ok(())
}

fn find_parent(
    executor: &dyn Executor,
    path: &Path,
    is_privileged: bool,
    is_creating: bool,
) -> Result<PathBuf, String> {
    for parent in path.ancestors().skip(1) {
        if !is_creating
            || exists(executor, parent, is_privileged).map_err(|error| error.to_string())?
        {
            return Ok(parent.to_owned());
        }
    }
    Err(format!(
        "No accessible parent directory for {}",
        path.display()
    ))
}

pub(super) fn read_text(
    executor: &dyn Executor,
    path: &Path,
    is_privileged: bool,
) -> io::Result<String> {
    if !is_privileged {
        let mut text = String::new();
        open_regular(path)
            .and_then(|mut file| file.read_to_string(&mut text))
            .map_err(|error| path_error("read", path, error))?;
        return Ok(text);
    }
    let call = Call::new("sh", ["-c", "if test -f \"$1\"; then exec cat -- \"$1\"; else echo 'Not a regular file' >&2; exit 1; fi", "sh"])
        .arg(path).sudo();
    let response = executor
        .run(&call)
        .map_err(|error| path_error("read", path, error))?;
    response
        .check()
        .map_err(|error| path_error("read", path, io::Error::other(error)))?;
    String::from_utf8(response.stdout).map_err(|error| {
        path_error(
            "read",
            path,
            io::Error::new(io::ErrorKind::InvalidData, error),
        )
    })
}

fn path_error(action: &str, path: &Path, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("Cannot {action} {}: {error}", path.display()),
    )
}

fn run(executor: &dyn Executor, call: &Call) -> Result<Response, String> {
    executor
        .run(call)
        .map_err(|error| format!("{call}: {error}"))
}

pub(super) fn check_owner(contents: &str, current_user: &User) -> Result<(), String> {
    let owner = unit_owner(contents)
        .ok_or_else(|| "Cannot determine an unambiguous User= in [Service]".to_owned())?;
    if owner == current_user.name || owner.parse::<u32>().ok() == Some(current_user.uid.as_raw()) {
        return Ok(());
    }
    Err(format!(
        "Run uninstall as the user named by User= ({owner})"
    ))
}

fn unit_owner(contents: &str) -> Option<&str> {
    let mut is_service = false;
    let mut owner = None;
    for line in contents.lines().map(str::trim) {
        if line.starts_with(['#', ';']) || line.is_empty() {
            continue;
        }
        if line.ends_with('\\') {
            return None;
        }
        if line.starts_with('[') {
            is_service = line == "[Service]";
        } else if is_service
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == "User"
        {
            let value = value.trim();
            if owner.is_some() || !is_account_name(value) {
                return None;
            }
            owner = Some(value);
        }
    }
    owner
}

pub(super) fn is_account_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}
