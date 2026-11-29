use std::fs;
use std::path::Path;
use std::process::{Command, Output};

#[path = "support/session_bus.rs"]
mod session_bus;

use session_bus::SessionBus;

fn launch(bus: &SessionBus, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_true-switcher"))
        .args(args)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("process-config"))
        .env("XDG_CACHE_HOME", home.join("process-cache"))
        .env("XDG_STATE_HOME", home.join("process-state"))
        .output()
        .unwrap()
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
    let directory = base.join("true-switcher");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("config.toml"), "invalid TOML").unwrap();
}

fn assert_error_tray_paths(output: Output, config: &Path, cache: &Path) {
    let config = config.join("true-switcher");
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains(config.join("config.toml").to_str().unwrap()),
        "{stderr}"
    );
    assert!(config.join("dict-sources.toml").is_file());
    assert!(config.join("sounds.toml").is_file());
    for name in ["e_light.svg", "e_dark.svg", "e_red.svg"] {
        assert!(cache.join("true-switcher/icons").join(name).is_file());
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
        launch(&bus, home.path(), &[]),
        &process_config,
        &process_cache,
    );
    let args = ["--xdg-from-user-systemd"];
    assert_error_tray_paths(
        launch(&bus, home.path(), &args),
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
        launch(&bus, home.path(), &args),
        &manager_config,
        &manager_cache,
    );

    for config in [&fallback_config, &process_config, &manager_config] {
        assert_eq!(
            fs::read_to_string(config.join("true-switcher/config.toml")).unwrap(),
            "invalid TOML"
        );
    }
    assert!(
        process_cache
            .join("true-switcher/icons/e_red.svg")
            .is_file()
    );
}
