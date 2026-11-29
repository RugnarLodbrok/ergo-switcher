use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy, connection::Builder};
use zbus::proxy::CacheProperties;

pub(crate) const SYSTEMD_FLAG: &str = "--xdg-from-user-systemd";
const CONFIG_HOME: &str = "XDG_CONFIG_HOME";
const STATE_HOME: &str = "XDG_STATE_HOME";
const CACHE_HOME: &str = "XDG_CACHE_HOME";
const SYSTEMD_SERVICE: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";
const ENVIRONMENT_TIMEOUT: Duration = Duration::from_secs(2);

static DIRECTORIES: OnceLock<Directories> = OnceLock::new();

pub(crate) struct Directories {
    pub config: Option<PathBuf>,
    pub state: Option<PathBuf>,
    pub cache: Option<PathBuf>,
}

pub(crate) fn get() -> &'static Directories {
    DIRECTORIES
        .get()
        .expect("XDG directories initialized at startup")
}

pub(crate) fn initialize(is_systemd_requested: bool) {
    let home = env::var_os("HOME");
    DIRECTORIES.get_or_init(|| {
        if is_systemd_requested {
            let environment = Builder::session()
                .and_then(|builder| builder.method_timeout(ENVIRONMENT_TIMEOUT).build())
                .and_then(|connection| systemd_environment(&connection));
            let environment = environment.unwrap_or_else(|error| {
                log::warn!("ergo-switcher: cannot read the user systemd environment: {error}");
                Vec::new()
            });
            Directories::from_systemd(home.as_deref(), &environment)
        } else {
            Directories::resolve(home.as_deref(), |name| env::var_os(name))
        }
    });
}

fn systemd_environment(connection: &Connection) -> zbus::Result<Vec<String>> {
    let proxy = zbus::blocking::proxy::Builder::<Proxy<'_>>::new(connection)
        .destination(SYSTEMD_SERVICE)?
        .path(SYSTEMD_PATH)?
        .interface(SYSTEMD_MANAGER)?
        .cache_properties(CacheProperties::No)
        .build()?;
    proxy.get_property("Environment")
}

impl Directories {
    fn from_systemd(home: Option<&OsStr>, environment: &[String]) -> Self {
        Self::resolve(home, |name| {
            environment.iter().find_map(|value| {
                let (key, value) = value.split_once('=')?;
                (key == name).then(|| value.into())
            })
        })
    }

    fn resolve(home: Option<&OsStr>, lookup: impl Fn(&str) -> Option<OsString>) -> Self {
        Self {
            config: directory(lookup(CONFIG_HOME), home, ".config"),
            state: directory(lookup(STATE_HOME), home, ".local/state"),
            cache: directory(lookup(CACHE_HOME), home, ".cache"),
        }
    }
}

fn directory(value: Option<OsString>, home: Option<&OsStr>, default: &str) -> Option<PathBuf> {
    value
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            home.map(Path::new)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(default))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_launch_selects_absolute_paths_from_process_environment() {
        let paths = Directories::resolve(Some(OsStr::new("/home/user")), |name| {
            Some(format!("/process/{name}").into())
        });
        assert_eq!(paths.config.unwrap(), Path::new("/process/XDG_CONFIG_HOME"));
        assert_eq!(paths.state.unwrap(), Path::new("/process/XDG_STATE_HOME"));
        assert_eq!(paths.cache.unwrap(), Path::new("/process/XDG_CACHE_HOME"));
    }

    #[test]
    fn systemd_launch_selects_manager_paths_with_independent_home_fallbacks() {
        let paths = Directories::from_systemd(
            Some(OsStr::new("/home/user")),
            &[
                "XDG_CONFIG_HOME=/manager/config=custom".into(),
                "XDG_STATE_HOME=relative".into(),
                "XDG_CACHE_HOME=".into(),
                "HOME=/ignored/home".into(),
            ],
        );
        assert_eq!(paths.config.unwrap(), Path::new("/manager/config=custom"));
        assert_eq!(paths.state.unwrap(), Path::new("/home/user/.local/state"));
        assert_eq!(paths.cache.unwrap(), Path::new("/home/user/.cache"));
    }
}
