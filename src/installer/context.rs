use std::{
    env,
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use ring::digest::{Context, Digest, SHA256};

use crate::lifecycle::RESTART_EXIT_CODE;

pub(super) const BINARY: &str = "/usr/local/bin/ergo-switcher";
pub(super) const SYSTEM_SERVICE: &str = "ergo-switcher.service";
pub(super) const SESSION_SERVICE: &str = "ergo-switcher-session.service";
pub(super) const SYSTEM_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const SYSTEM_UNIT: &str = "/etc/systemd/system/ergo-switcher.service";
const POLKIT_RULE: &str = "/etc/polkit-1/rules.d/49-ergo-switcher.rules";
const EXECUTABLE: &str = "/proc/self/exe";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Component {
    Binary,
    System,
    Session,
    Polkit,
}

impl Component {
    pub const INSTALL: [Self; 4] = [Self::Binary, Self::System, Self::Session, Self::Polkit];
    pub const REMOVE: [Self; 4] = [Self::Session, Self::System, Self::Polkit, Self::Binary];

    pub fn path(self, paths: &Paths) -> Option<&Path> {
        match self {
            Self::Binary => Some(&paths.binary),
            Self::System => Some(&paths.system),
            Self::Session => paths.session.as_deref().ok(),
            Self::Polkit => Some(&paths.polkit),
        }
    }

    pub fn is_privileged(self) -> bool {
        !matches!(self, Self::Session)
    }

    pub fn staging_name(self) -> &'static str {
        match self {
            Self::Binary => "ergo-switcher",
            Self::System => SYSTEM_SERVICE,
            Self::Session => SESSION_SERVICE,
            Self::Polkit => "49-ergo-switcher.rules",
        }
    }
}

pub(super) struct Paths {
    pub binary: PathBuf,
    pub system: PathBuf,
    pub session: Result<PathBuf, String>,
    pub polkit: PathBuf,
}

impl Paths {
    pub fn from_environment() -> Self {
        Self {
            binary: BINARY.into(),
            system: SYSTEM_UNIT.into(),
            session: config_home(env::var_os("XDG_CONFIG_HOME"), env::var_os("HOME"))
                .map(|path| path.join("systemd/user").join(SESSION_SERVICE)),
            polkit: POLKIT_RULE.into(),
        }
    }
}

fn is_value(value: &OsString) -> bool {
    !value.is_empty()
}

fn config_home(config: Option<OsString>, home: Option<OsString>) -> Result<PathBuf, String> {
    let (path, name) = if let Some(config) = config.filter(is_value) {
        (Some(config), "XDG_CONFIG_HOME")
    } else {
        (
            home.filter(is_value)
                .map(|home| Path::new(&home).join(".config").into_os_string()),
            "HOME/.config",
        )
    };
    existing_directory(path, name)
}

fn existing_directory(path: Option<OsString>, name: &str) -> Result<PathBuf, String> {
    let path = path
        .filter(is_value)
        .map(PathBuf::from)
        .ok_or_else(|| format!("{name} is unset or empty"))?;
    if !path.is_absolute() {
        return Err(format!("{name} must be absolute: {}", path.display()));
    }
    match path.metadata() {
        Ok(metadata) if metadata.is_dir() => Ok(path),
        Ok(_) => Err(format!("{name} is not a directory: {}", path.display())),
        Err(error) => Err(format!(
            "Cannot access {name} at {}: {error}",
            path.display()
        )),
    }
}

pub(super) struct UnitContents {
    pub system: String,
    pub session: String,
    pub polkit: String,
}

impl UnitContents {
    pub fn with_runtime(
        runtime: Option<OsString>,
        bus: Option<OsString>,
        user: &str,
    ) -> Result<Self, String> {
        let runtime = existing_directory(runtime, "XDG_RUNTIME_DIR")?;
        let bus = bus
            .filter(is_value)
            .unwrap_or_else(|| dbus_address(&runtime).into());
        Ok(Self {
            system: system_unit(&runtime, &bus, user),
            session: session_unit(),
            polkit: polkit_rule(user),
        })
    }

    pub fn get(&self, component: Component) -> Option<&str> {
        match component {
            Component::Binary => None,
            Component::System => Some(&self.system),
            Component::Session => Some(&self.session),
            Component::Polkit => Some(&self.polkit),
        }
    }
}

fn dbus_address(runtime: &Path) -> String {
    let mut address = String::from("unix:path=");
    for &byte in runtime.join("bus").as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"_-/.*".contains(&byte) {
            address.push(char::from(byte));
        } else {
            use std::fmt::Write;
            let _ = write!(&mut address, "%{byte:02X}");
        }
    }
    address
}

fn systemd_string(value: &[u8]) -> String {
    let mut escaped = String::from("\"");
    for &byte in value {
        match byte {
            b'%' => escaped.push_str("%%"),
            b'"' => escaped.push_str("\\\""),
            b'\\' => escaped.push_str("\\\\"),
            b' '..=b'~' => escaped.push(char::from(byte)),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut escaped, "\\x{byte:02x}");
            }
        }
    }
    escaped.push('"');
    escaped
}

fn system_unit(runtime: &Path, bus: &OsString, user: &str) -> String {
    let runtime = [
        b"XDG_RUNTIME_DIR=".as_slice(),
        runtime.as_os_str().as_encoded_bytes(),
    ]
    .concat();
    let bus = [
        b"DBUS_SESSION_BUS_ADDRESS=".as_slice(),
        bus.as_encoded_bytes(),
    ]
    .concat();
    format!(
        "[Unit]\nDescription=Ergo Switcher\n\n\
         [Service]\nType=simple\nUser={user}\nSupplementaryGroups=input\n\
         Environment={}\nEnvironment={}\nEnvironment=PATH={SYSTEM_PATH}\n\
         ExecStart={BINARY} {}\nSuccessExitStatus={RESTART_EXIT_CODE}\nRestartForceExitStatus={RESTART_EXIT_CODE}\n",
        systemd_string(&runtime),
        systemd_string(&bus),
        crate::xdg::SYSTEMD_FLAG,
    )
}

fn session_unit() -> String {
    format!(
        "[Unit]\nDescription=Ergo Switcher graphical session\n\
         Requisite=graphical-session.target\nAfter=graphical-session.target\nPartOf=graphical-session.target\n\n\
         [Service]\nType=oneshot\nRemainAfterExit=yes\n\
         ExecStart=systemctl --system start {SYSTEM_SERVICE}\n\
         ExecStopPost=systemctl --system stop {SYSTEM_SERVICE}\n\n\
         [Install]\nWantedBy=xdg-desktop-autostart.target\n"
    )
}

fn polkit_rule(user: &str) -> String {
    // The account name is validated before it is used in unit and Polkit syntax.
    format!(
        "polkit.addRule(function(action, subject) {{\n\
         \x20   if (action.id == \"org.freedesktop.systemd1.manage-units\" &&\n\
         \x20       subject.user == \"{user}\" &&\n\
         \x20       action.lookup(\"unit\") == \"{SYSTEM_SERVICE}\" &&\n\
         \x20       (action.lookup(\"verb\") == \"start\" || action.lookup(\"verb\") == \"stop\" ||\n\
         \x20        action.lookup(\"verb\") == \"restart\")) {{\n\
         \x20       return polkit.Result.YES;\n\
         \x20   }}\n}});\n"
    )
}

pub(super) struct Source {
    pub path: PathBuf,
    pub file: File,
}

impl Source {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            path: fs::read_link(EXECUTABLE)?,
            file: File::open(EXECUTABLE)?,
        })
    }

    pub fn stage(&mut self, destination: &Path) -> io::Result<()> {
        self.file.rewind()?;
        io::copy(&mut self.file, &mut File::create(destination)?)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BinaryRemoval {
    Missing,
    Keep,
    Remove,
}

pub(super) fn binary_removal(
    source: io::Result<Source>,
    installed: &Path,
) -> Result<BinaryRemoval, String> {
    let read_installed = |error: io::Error| {
        format!(
            "Could not read the installed binary `{}` ({error}).\nRemove this file manually, then rerun `uninstall`.",
            installed.display()
        )
    };
    let mut file = match open_regular(installed) {
        Ok(file) => file,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && installed
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            return Ok(BinaryRemoval::Missing);
        }
        Err(error) => return Err(read_installed(error)),
    };
    let installed_metadata = file.metadata().map_err(read_installed)?;
    let mut source = source.map_err(|error| format!(
        "Could not read the running binary `{EXECUTABLE}` ({error}).\nRun `{} uninstall` to remove the installation.",
        installed.display()
    ))?;
    let read_source = |error: io::Error| {
        format!(
            "Could not read the running binary `{}` ({error}).\nRun `{} uninstall` to remove the installation.",
            source.path.display(),
            installed.display()
        )
    };
    if same_file(
        &source.file.metadata().map_err(read_source)?,
        &installed_metadata,
    ) {
        return Ok(BinaryRemoval::Keep);
    }
    let installed_digest = checksum(&mut file).map_err(read_installed)?;
    let source_digest = checksum(&mut source.file).map_err(read_source)?;
    if installed_digest.as_ref() == source_digest.as_ref() {
        return Ok(BinaryRemoval::Remove);
    }
    Err(format!(
        "This binary differs from the installed one.\nRun `{} uninstall` to remove the installation.",
        installed.display()
    ))
}

pub(super) fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

fn checksum(file: &mut File) -> io::Result<Digest> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    file.rewind()?;
    let mut digest = Context::new(&SHA256);
    let mut buffer = [0; 16 * 1024];
    loop {
        let length = file.read(&mut buffer)?;
        if length == 0 {
            return Ok(digest.finish());
        }
        digest.update(&buffer[..length]);
    }
}

pub(super) fn same_file(first: &Metadata, second: &Metadata) -> bool {
    (first.dev(), first.ino()) == (second.dev(), second.ino())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn config_home_uses_only_an_absolute_existing_selection_and_falls_back_for_empty() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config");
        fs::create_dir(&config).unwrap();
        let home = Some(home.path().as_os_str().to_owned());
        assert_eq!(config_home(None, home.clone()).unwrap(), config);
        assert_eq!(
            config_home(Some(OsString::new()), home.clone()).unwrap(),
            config
        );

        let custom = config.join("custom config");
        fs::create_dir(&custom).unwrap();
        assert_eq!(
            config_home(Some(custom.as_os_str().into()), home.clone()).unwrap(),
            custom
        );
        assert!(
            config_home(Some("relative".into()), home.clone())
                .unwrap_err()
                .contains("must be absolute")
        );
        assert!(
            config_home(Some(custom.join("missing").into()), home)
                .unwrap_err()
                .contains("missing")
        );
    }

    #[test]
    fn system_unit_escapes_environment_and_the_fallback_dbus_address_independently() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = directory.path().join("space %,\\\"é");
        fs::create_dir(&runtime).unwrap();
        let path = runtime.into_os_string();
        let generated =
            UnitContents::with_runtime(Some(path.clone()), Some(OsString::new()), "alice").unwrap();
        assert!(generated.system.contains(r#"space %%,\\\"\xc3\xa9""#));
        assert!(
            generated
                .system
                .contains("space%%20%%25%%2C%%5C%%22%%C3%%A9/bus")
        );

        let configured =
            UnitContents::with_runtime(Some(path), Some("unix:path=/tmp/a%20b".into()), "alice")
                .unwrap();
        assert!(
            configured
                .system
                .contains(r#"Environment="DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/a%%20b""#)
        );

        for invalid in [None, Some(OsString::new()), Some("relative".into())] {
            assert!(
                UnitContents::with_runtime(invalid, None, "alice")
                    .err()
                    .unwrap()
                    .contains("XDG_RUNTIME_DIR")
            );
        }
    }

    #[test]
    fn installed_binary_is_recognized_by_identity_before_compared_by_content() {
        let directory = tempfile::tempdir().unwrap();
        let installed = directory.path().join("ergo-switcher");
        let alias = directory.path().join("path-alias");
        let other = directory.path().join("copy");
        fs::write(&installed, "same content").unwrap();
        fs::copy(&installed, &other).unwrap();
        symlink(&installed, &alias).unwrap();
        let source = Source {
            file: File::open(&alias).unwrap(),
            path: alias,
        };
        assert_eq!(
            binary_removal(Ok(source), &installed).unwrap(),
            BinaryRemoval::Keep
        );
        let source = Source {
            file: File::open(&other).unwrap(),
            path: other,
        };
        assert_eq!(
            binary_removal(Ok(source), &installed).unwrap(),
            BinaryRemoval::Remove
        );
        let source = Source {
            file: File::open(directory.path()).unwrap(),
            path: directory.path().to_owned(),
        };
        assert!(
            binary_removal(Ok(source), &installed)
                .unwrap_err()
                .contains("Could not read the running binary")
        );
        fs::remove_file(&installed).unwrap();
        assert_eq!(
            binary_removal(Err(io::ErrorKind::PermissionDenied.into()), &installed).unwrap(),
            BinaryRemoval::Missing
        );
    }
}
