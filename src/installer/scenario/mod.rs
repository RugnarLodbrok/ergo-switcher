pub(super) mod entry;
pub(super) mod execution;
mod plan;
mod selinux;
mod systemd;

use std::cell::RefCell;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use super::framework::{ActionReadOnly, Context, Outcome, Status};

const SESSION_NAME: &str = "ergo-switcher-session.service";
const SYSTEM_TEMPLATE: &str = include_str!("../templates/ergo-switcher.service");
const SESSION_TEMPLATE: &str = include_str!("../templates/ergo-switcher-session.service");
const POLKIT_TEMPLATE: &str = include_str!("../templates/49-ergo-switcher.rules");

#[derive(Clone)]
pub struct Paths {
    pub binary: PathBuf,
    pub system: PathBuf,
    pub session: PathBuf,
    pub polkit: PathBuf,
}

impl Paths {
    pub fn from_environment(config: Option<&OsStr>, home: Option<&OsStr>) -> io::Result<Self> {
        let config = match config.filter(|value| !value.is_empty()) {
            Some(value) => PathBuf::from(value),
            None => PathBuf::from(
                home.filter(|value| !value.is_empty())
                    .ok_or_else(|| invalid("XDG_CONFIG_HOME or HOME/.config is unset or empty"))?,
            )
            .join(".config"),
        };
        let config = existing_directory(&config, "XDG_CONFIG_HOME or HOME/.config")?;
        Ok(Self {
            binary: "/usr/local/bin/ergo-switcher".into(),
            system: "/etc/systemd/system/ergo-switcher.service".into(),
            session: config.join("systemd/user").join(SESSION_NAME),
            polkit: "/etc/polkit-1/rules.d/49-ergo-switcher.rules".into(),
        })
    }
}

pub struct Contents {
    pub system: String,
    pub session: String,
    pub polkit: String,
}

pub struct InstallerContext {
    pub core: Context,
    pub state: Rc<RefCell<InstallerState>>,
}

pub struct InstallerState {
    pub user: String,
    pub contents: Option<Contents>,
    pub selinux_tool_missing: Option<String>,
    pub is_selinux_available: bool,
}

pub struct PrepareUnitContents {
    pub state: Rc<RefCell<InstallerState>>,
    pub runtime: Option<std::ffi::OsString>,
    pub bus: Option<std::ffi::OsString>,
}

impl ActionReadOnly for PrepareUnitContents {
    fn check(&mut self, _ctx: &mut Context) -> io::Result<Outcome> {
        let mut state = self.state.borrow_mut();
        state.contents = Some(prepare_contents(
            &state.user,
            self.runtime.as_deref(),
            self.bus.as_deref(),
        )?);
        Ok(Outcome {
            status: Status::Ok,
            message: None,
        })
    }
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub fn validate_user(user: &str) -> io::Result<()> {
    let mut bytes = user.bytes();
    let first = bytes.next();
    if !first.is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid(format!(
            "Unsupported account name for a systemd unit: {user}"
        )));
    }
    Ok(())
}

fn existing_directory<'a>(path: &'a Path, label: &str) -> io::Result<&'a Path> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(invalid(format!(
            "{label} must name an existing absolute directory: {}",
            path.display()
        )));
    }
    Ok(path)
}

fn systemd_string(value: &[u8]) -> String {
    let mut out = String::from("\"");
    for &byte in value {
        match byte {
            b'%' => out.push_str("%%"),
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            32..=126 => out.push(char::from(byte)),
            _ => out.push_str(&format!("\\x{byte:02x}")),
        }
    }
    out.push('"');
    out
}

fn bus_address(runtime: &Path) -> Vec<u8> {
    let mut result = b"unix:path=".to_vec();
    for &b in runtime.join("bus").as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"_-/.*".contains(&b) {
            result.push(b);
        } else {
            result.extend_from_slice(format!("%{b:02X}").as_bytes());
        }
    }
    result
}

pub fn prepare_contents(
    user: &str,
    runtime: Option<&OsStr>,
    bus: Option<&OsStr>,
) -> io::Result<Contents> {
    validate_user(user)?;
    let runtime = runtime
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid("XDG_RUNTIME_DIR is unset or empty"))?;
    let runtime = existing_directory(Path::new(runtime), "XDG_RUNTIME_DIR")?;
    let bus = bus
        .filter(|v| !v.is_empty())
        .map(|v| v.as_bytes().to_vec())
        .unwrap_or_else(|| bus_address(runtime));
    let mut runtime_assignment = b"XDG_RUNTIME_DIR=".to_vec();
    runtime_assignment.extend_from_slice(runtime.as_os_str().as_bytes());
    let mut bus_assignment = b"DBUS_SESSION_BUS_ADDRESS=".to_vec();
    bus_assignment.extend_from_slice(&bus);
    let system = SYSTEM_TEMPLATE
        .replace("{user}", user)
        .replace(
            "{xdg_runtime_dir_assignment}",
            &systemd_string(&runtime_assignment),
        )
        .replace(
            "{dbus_session_bus_address_assignment}",
            &systemd_string(&bus_assignment),
        );
    let polkit = POLKIT_TEMPLATE
        .replace("{user}", user)
        .replace("{{", "{")
        .replace("}}", "}");
    Ok(Contents {
        system,
        session: SESSION_TEMPLATE.into(),
        polkit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_existing_absolute_config() {
        let root = tempfile::tempdir_in("/tmp").unwrap();
        std::fs::create_dir(root.path().join(".config")).unwrap();
        let paths = Paths::from_environment(None, Some(root.path().as_os_str())).unwrap();
        assert_eq!(
            paths.session,
            root.path().join(".config/systemd/user").join(SESSION_NAME)
        );
        assert!(Paths::from_environment(Some(OsStr::new("relative")), None).is_err());
        assert!(
            Paths::from_environment(Some(root.path().join("missing").as_os_str()), None).is_err()
        );
        assert_eq!(
            Paths::from_environment(Some(root.path().as_os_str()), None)
                .unwrap()
                .session,
            root.path().join("systemd/user").join(SESSION_NAME)
        );
    }

    #[test]
    fn validates_user_and_runtime() {
        for name in ["", "1user", "a b", "a.b", "é"] {
            assert!(validate_user(name).is_err());
        }
        for name in ["user", "_a-1"] {
            assert!(validate_user(name).is_ok());
        }
        assert!(prepare_contents("user", None, None).is_err());
        assert!(prepare_contents("user", Some(OsStr::new("relative")), None).is_err());
    }

    #[test]
    fn prepares_templates_and_escapes_environment() {
        let root = tempfile::Builder::new()
            .prefix("runtime ~")
            .tempdir_in("/tmp")
            .unwrap();
        let result = prepare_contents(
            "alice",
            Some(root.path().as_os_str()),
            Some(OsStr::new("unix:path=\"a\\b%")),
        )
        .unwrap();
        assert!(result.system.contains("User=alice\n"));
        assert!(
            result
                .system
                .contains("DBUS_SESSION_BUS_ADDRESS=unix:path=\\\"a\\\\b%%")
        );
        assert_eq!(result.session, SESSION_TEMPLATE);
        assert_eq!(
            result.system,
            format!(
                "[Unit]\nDescription=Ergo Switcher\n\n[Service]\nType=simple\nUser=alice\nSupplementaryGroups=input\nEnvironment=\"XDG_RUNTIME_DIR={}\"\nEnvironment=\"DBUS_SESSION_BUS_ADDRESS=unix:path=\\\"a\\\\b%%\"\nEnvironment=PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\nExecStart=/usr/local/bin/ergo-switcher --xdg-from-user-systemd\nSuccessExitStatus=75\nRestartForceExitStatus=75\n",
                root.path().display()
            )
        );
        assert_eq!(
            result.session,
            "[Unit]\nDescription=Ergo Switcher graphical session\nRequisite=graphical-session.target\nAfter=graphical-session.target\nPartOf=graphical-session.target\n\n[Service]\nType=oneshot\nRemainAfterExit=yes\nExecStart=systemctl --system start ergo-switcher.service\nExecStopPost=systemctl --system stop ergo-switcher.service\n\n[Install]\nWantedBy=xdg-desktop-autostart.target\n"
        );
        assert_eq!(
            result.polkit,
            "polkit.addRule(function(action, subject) {\n    if (action.id == \"org.freedesktop.systemd1.manage-units\" &&\n        subject.user == \"alice\" &&\n        action.lookup(\"unit\") == \"ergo-switcher.service\" &&\n        (action.lookup(\"verb\") == \"start\" || action.lookup(\"verb\") == \"stop\" ||\n         action.lookup(\"verb\") == \"restart\")) {\n        return polkit.Result.YES;\n    }\n});\n"
        );
        assert!(result.polkit.contains("subject.user == \"alice\""));
        assert!(!result.polkit.contains("{{"));
        let calculated = prepare_contents("alice", Some(root.path().as_os_str()), None).unwrap();
        assert!(calculated.system.contains("runtime%%20%%7E"));
        assert_eq!(systemd_string(b"\xff\n%"), "\"\\xff\\x0a%%\"");
    }
}

pub struct CheckOwner {
    pub path: PathBuf,
    pub state: Rc<RefCell<InstallerState>>,
}
impl CheckOwner {
    fn check(&self, ctx: &mut Context) -> io::Result<Outcome> {
        use super::framework::Executor;
        if !super::framework::files::exists(ctx, &self.path, ctx.is_root_available)? {
            return Ok(Outcome {
                status: Status::Ok,
                message: None,
            });
        }
        let content = if ctx.is_root_available {
            let output = ctx.executor.run(
                &["cat".into(), "--".into(), self.path.as_os_str().into()],
                true,
            )?;
            if output.return_code != Some(0) {
                return Err(io::Error::other(format!(
                    "Cannot read {}",
                    self.path.display()
                )));
            }
            String::from_utf8_lossy(&output.stdout).into_owned()
        } else {
            std::fs::read_to_string(&self.path)?
        };
        let user = &self.state.borrow().user;
        let mut section = "";
        let mut owners = Vec::new();
        for line in content.lines().map(str::trim) {
            if line.starts_with('[') && line.ends_with(']') {
                section = &line[1..line.len() - 1];
            }
            if let Some((key, value)) = line.split_once('=') {
                if section == "Service" && key.trim() == "User" {
                    owners.push(value.trim());
                }
            }
        }
        Ok(if owners == [user.as_str()] {
            Outcome {
                status: Status::Ok,
                message: None,
            }
        } else {
            Outcome {
                status: Status::Failed,
                message: Some(format!(
                    "Cannot confirm User={user} in {}",
                    self.path.display()
                )),
            }
        })
    }
}
impl super::framework::ActionLogic for CheckOwner {
    fn dry_run(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        match self.check(ctx) {
            Err(error)
                if !ctx.is_root_available && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                Ok(Outcome {
                    status: Status::NeedRoot,
                    message: None,
                })
            }
            result => result,
        }
    }
    fn apply_impl(&mut self, ctx: &mut Context) -> io::Result<Outcome> {
        self.check(ctx)
    }
}
