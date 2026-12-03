mod config;
mod dictionary;
mod focus;
mod history;
mod hold;
mod hotkeys;
mod input;
mod input_events;
mod installer;
mod kde;
mod key_codes;
mod layout;
mod learned_rules;
mod lifecycle;
pub mod output;
mod punctuation;
mod score;
mod sound;
mod statistics;
mod switch_rules;
mod switcher;
#[cfg(test)]
mod test_logging;
mod tray;
mod word;
mod xdg;
mod xkb;

use clap::{Arg, ArgAction, Command};
use lifecycle::{RESTART_EXIT_CODE, ShutdownReason};
use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;
use std::time::Duration;
use switcher::Switcher;

const KEYBOARD_DISCOVERY_DELAY: Duration = Duration::from_millis(500);
const DIRECT_START_WARNING: &str = concat!(
    "Starting outside the systemd service: required permissions might be missing.\n",
    "For intended usage, see `ergo-switcher install --help`.",
);

fn run() -> io::Result<ShutdownReason> {
    let (sender, events) = input_events::InputEvents::new();
    lifecycle::start_signals(sender.clone())?;
    let (mut config, config_file, auto_switch, sound) = match prepare_configuration() {
        Ok(prepared) => prepared,
        Err(error) => {
            log::error!("ergo-switcher: {error}");
            return tray::Tray::run_error(error, sender, events);
        }
    };

    let is_dictionary_pair_loaded = auto_switch.dictionaries.is_pair_loaded();
    let warning = disable_autoswitch_without_pair(&mut config, is_dictionary_pair_loaded);
    if let Some(warning) = warning {
        log::warn!("ergo-switcher: {warning}");
    }
    log::set_max_level(config.general.log_level);
    let tray_events = tray::Tray::start(
        sender.clone(),
        &config,
        config_file,
        is_dictionary_pair_loaded,
        warning,
    )?;

    let desktop = kde::KdePlasma::new()?;
    let keyboard = output::KeyboardOutput::new()?;
    let statistics = statistics::Statistics::start();

    let _focus_service = focus::FocusService::start(sender.clone())?;
    let layouts = kde::LayoutTracker::start(sender.clone());

    let mut input = input::Input::open(
        events,
        sender,
        &config,
        statistics.clone(),
        auto_switch,
        tray_events,
        sound.clone(),
    )?;

    let mut switcher = Switcher {
        desktop,
        keyboard,
        statistics,
        sound,
        layouts,
    };

    match input.wait_for_keyboard_discovery(KEYBOARD_DISCOVERY_DELAY) {
        Ok(()) => log::info!("Ready"),
        Err(lifecycle::ProcessingError::Interrupted) => {}
        Err(lifecycle::ProcessingError::Io(error)) => return Err(error),
    }

    switcher.process_requests(&mut input)
}

fn disable_autoswitch_without_pair(
    config: &mut config::Configuration,
    is_dictionary_pair_loaded: bool,
) -> Option<&'static str> {
    if config.general.auto_switch && !is_dictionary_pair_loaded {
        config.general.auto_switch = false;
        Some("Dictionary auto-switch disabled: two current dictionaries are required")
    } else {
        None
    }
}

fn prepare_configuration() -> Result<
    (
        config::Configuration,
        config::ConfigurationFile,
        switch_rules::AutoSwitch,
        sound::Sound,
    ),
    String,
> {
    config::load_for_startup().and_then(|(config, file, sound)| {
        let learned = learned_rules::LearnedRules::load(file.learned_rules_path())
            .map_err(|error| format!("Configuration: {error}"))?;
        switch_rules::AutoSwitch::new(&config, file.directory(), learned)
            .map(|auto_switch| (config, file, auto_switch, sound))
            .map_err(|error| format!("Configuration: {error}"))
    })
}

fn cli() -> Command {
    use installer::Operation;
    Command::new("ergo-switcher")
        .about("Run the Ergo Switcher service or a subcommand")
        .disable_help_subcommand(true)
        .args_conflicts_with_subcommands(true)
        .arg(
            Arg::new(xdg::SYSTEMD_OPTION)
                .long(xdg::SYSTEMD_OPTION)
                .action(ArgAction::SetTrue)
                .help("Read XDG paths from the user systemd environment"),
        )
        .subcommand(score::command())
        .subcommand(Operation::Install.command())
        .subcommand(Operation::Uninstall.command())
}

fn dispatch(
    matches: &clap::ArgMatches,
    mut install: impl FnMut(installer::Operation, installer::Options) -> ExitCode,
    mut score: impl FnMut(&clap::ArgMatches) -> ExitCode,
    mut service: impl FnMut(bool) -> ExitCode,
) -> ExitCode {
    use installer::Operation;
    match matches.subcommand() {
        Some((score::COMMAND, args)) => score(args),
        Some((installer::INSTALL, args)) => {
            install(Operation::Install, installer::Options::from_matches(args))
        }
        Some((installer::UNINSTALL, args)) => {
            install(Operation::Uninstall, installer::Options::from_matches(args))
        }
        Some(_) => unreachable!("clap only accepts registered subcommands"),
        None => service(matches.get_flag(xdg::SYSTEMD_OPTION)),
    }
}

fn main() -> ExitCode {
    let matches = cli().get_matches();
    dispatch(
        &matches,
        installer::run,
        |args| {
            xdg::initialize(false);
            score::run(score::Options::from_matches(args))
        },
        run_service,
    )
}

fn run_service(is_xdg_from_user_systemd: bool) -> ExitCode {
    let stderr = io::stderr();
    if stderr.is_terminal() {
        let _ = writeln!(stderr.lock(), "{DIRECT_START_WARNING}");
    }
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Trace)
        .init();
    log::set_max_level(log::LevelFilter::Info);
    xdg::initialize(is_xdg_from_user_systemd);
    match run() {
        Ok(ShutdownReason::Stop) => ExitCode::SUCCESS,
        Ok(ShutdownReason::Restart) => {
            log::info!(
                "Restart requested; exiting with status {RESTART_EXIT_CODE}. Automatic restart requires systemd"
            );
            ExitCode::from(RESTART_EXIT_CODE)
        }
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("ergo-switcher: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn installer_dispatches_once_before_other_initialization() {
        use crate::installer::{Operation, Options};
        use std::cell::Cell;
        use std::process::ExitCode;
        for (command, operation) in [
            ("install", Operation::Install),
            ("uninstall", Operation::Uninstall),
        ] {
            for result in [ExitCode::SUCCESS, ExitCode::FAILURE] {
                let matches = super::cli()
                    .try_get_matches_from(["ergo-switcher", command, "--dry-run", "--root", "-v"])
                    .unwrap();
                let calls = Cell::new(0);
                let actual = super::dispatch(
                    &matches,
                    |got_operation, got_options| {
                        calls.set(calls.get() + 1);
                        assert_eq!(got_operation, operation);
                        assert_eq!(
                            got_options,
                            Options {
                                is_dry_run: true,
                                is_root_requested: true,
                                is_verbose: true
                            }
                        );
                        result
                    },
                    |_| panic!("score initialized"),
                    |_| panic!("service initialized"),
                );
                assert_eq!(calls.get(), 1);
                assert_eq!(actual, result);
            }
        }
    }
    #[test]
    fn startup_without_a_pair_uses_effective_settings_without_saving() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        let contents = "hotkeys.switch_key = 'KEY_PAUSE'\ngeneral.auto_switch = true\ngeneral.pattern_switch = true\n";
        std::fs::write(&path, contents).unwrap();
        let (mut config, _) = crate::config::load_from(&path).unwrap();
        assert!(super::disable_autoswitch_without_pair(&mut config, true).is_none());
        let auto_switch =
            super::switch_rules::AutoSwitch::new(&config, directory.path(), Default::default())
                .unwrap();
        assert!(
            super::disable_autoswitch_without_pair(
                &mut config,
                auto_switch.dictionaries.is_pair_loaded()
            )
            .is_some()
        );
        let settings = crate::config::RuntimeSettings::from(&config);
        assert!(!settings.is_auto_switch);
        assert!(settings.is_pattern_switch);
        assert_eq!(std::fs::read_to_string(path).unwrap(), contents);
    }
}
