use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use nix::errno::Errno;
use nix::pty::{OpenptyResult, openpty};

#[path = "support/session_bus.rs"]
mod session_bus;

use session_bus::SessionBus;

const DIRECT_START_WARNING: &str = concat!(
    "Starting outside the systemd service: required permissions might be missing.\n",
    "For intended usage, see `ergo-switcher install --help`.\n",
);

fn launch(bus: &SessionBus, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ergo-switcher"));
    command
        .args(args)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("process-config"))
        .env("XDG_CACHE_HOME", home.join("process-cache"))
        .env("XDG_STATE_HOME", home.join("process-state"));
    command
}

fn launch_with_stderr_terminal(bus: &SessionBus, home: &Path, args: &[&str]) -> (Output, String) {
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let output = launch(bus, home, args)
        .stderr(Stdio::from(slave))
        .output()
        .unwrap();
    let mut stderr = Vec::new();
    if let Err(error) = File::from(master).read_to_end(&mut stderr) {
        assert_eq!(error.raw_os_error(), Some(Errno::EIO as i32));
    }
    (
        output,
        String::from_utf8(stderr).unwrap().replace("\r\n", "\n"),
    )
}
struct UserManager(Vec<String>);

#[zbus::interface(name = "org.freedesktop.systemd1.Manager")]
impl UserManager {
    #[zbus(property)]
    fn environment(&self) -> &[String] {
        &self.0
    }
}

fn invalid_config(base: &Path) {
    let directory = base.join("ergo-switcher");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("config.toml"), "invalid TOML").unwrap();
}

fn assert_error_tray_paths(output: Output, config: &Path, cache: &Path) {
    let config = config.join("ergo-switcher");
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(!stderr.contains(DIRECT_START_WARNING));
    assert!(
        stderr.contains(config.join("config.toml").to_str().unwrap()),
        "{stderr}"
    );
    assert!(config.join("dict-sources.toml").is_file());
    assert!(config.join("sounds.toml").is_file());
    for name in ["e_light.svg", "e_dark.svg", "e_red.svg"] {
        assert!(cache.join("ergo-switcher/icons").join(name).is_file());
    }
}

#[test]
fn service_restarts_with_manager_paths_and_leaves_old_files_in_place() {
    let bus = SessionBus::start();
    let home = tempfile::tempdir().unwrap();
    let fallback_config = home.path().join(".config");
    let fallback_cache = home.path().join(".cache");
    let process_config = home.path().join("process-config");
    let process_cache = home.path().join("process-cache");
    let manager_config = home.path().join("session-config");
    let manager_cache = home.path().join("session-cache");
    for config in [&fallback_config, &process_config, &manager_config] {
        invalid_config(config);
    }

    assert_error_tray_paths(
        launch(&bus, home.path(), &[]).output().unwrap(),
        &process_config,
        &process_cache,
    );
    let args = ["--xdg-from-user-systemd"];
    assert_error_tray_paths(
        launch(&bus, home.path(), &args).output().unwrap(),
        &fallback_config,
        &fallback_cache,
    );

    let manager = bus.connect();
    manager
        .object_server()
        .at(
            "/org/freedesktop/systemd1",
            UserManager(vec![
                format!("XDG_CONFIG_HOME={}", manager_config.display()),
                format!("XDG_CACHE_HOME={}", manager_cache.display()),
                "XDG_STATE_HOME=".into(),
            ]),
        )
        .unwrap();
    manager.request_name("org.freedesktop.systemd1").unwrap();
    assert_error_tray_paths(
        launch(&bus, home.path(), &args).output().unwrap(),
        &manager_config,
        &manager_cache,
    );

    for config in [&fallback_config, &process_config, &manager_config] {
        assert_eq!(
            fs::read_to_string(config.join("ergo-switcher/config.toml")).unwrap(),
            "invalid TOML"
        );
    }
    assert!(
        process_cache
            .join("ergo-switcher/icons/e_red.svg")
            .is_file()
    );
}

#[test]
fn direct_start_warns_on_stderr_terminal_before_initialization() {
    let bus = SessionBus::start();
    let home = tempfile::tempdir().unwrap();
    invalid_config(&home.path().join("process-config"));
    invalid_config(&home.path().join(".config"));

    for args in [&[][..], &["--xdg-from-user-systemd"]] {
        let (output, stderr) = launch_with_stderr_terminal(&bus, home.path(), args);
        assert!(!output.status.success());
        assert!(stderr.starts_with(DIRECT_START_WARNING), "{stderr}");
        assert!(stderr.contains("config.toml"), "{stderr}");
    }

    for args in [
        &["--help"][..],
        &["score", "--help"],
        &["install", "--help"],
        &["uninstall", "--help"],
    ] {
        let (output, stderr) = launch_with_stderr_terminal(&bus, home.path(), args);
        assert!(output.status.success(), "{args:?}");
        assert!(stderr.is_empty(), "{args:?}: {stderr}");
    }

    let (output, stderr) = launch_with_stderr_terminal(&bus, home.path(), &["score"]);
    assert!(!output.status.success());
    assert!(!stderr.contains(DIRECT_START_WARNING), "{stderr}");
}
