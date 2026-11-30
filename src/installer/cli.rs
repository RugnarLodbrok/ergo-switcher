use std::{
    ffi::{OsStr, OsString},
    process::ExitCode,
};

use clap::{Arg, ArgAction, Command};

const INSTALL: &str = "install";
const UNINSTALL: &str = "uninstall";
const DRY_RUN: &str = "dry-run";
const ROOT: &str = "root";
const VERBOSE: &str = "verbose";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Install,
    Uninstall,
}

impl Operation {
    pub(crate) fn from_command(command: Option<&OsStr>) -> Option<Self> {
        match command.and_then(OsStr::to_str) {
            Some(INSTALL) => Some(Self::Install),
            Some(UNINSTALL) => Some(Self::Uninstall),
            _ => None,
        }
    }

    fn command(self) -> Command {
        let (name, about) = match self {
            Self::Install => (INSTALL, "Install Ergo Switcher for the current user"),
            Self::Uninstall => (UNINSTALL, "Remove Ergo Switcher for the current user"),
        };
        Command::new(name)
            .bin_name(format!("ergo-switcher {name}"))
            .about(about)
            .arg(flag(DRY_RUN, "Show the plan and run read-only checks"))
            .arg(flag(ROOT, "Use sudo for read-only checks").requires(DRY_RUN))
            .arg(flag(VERBOSE, "Show file contents, commands and diagnostics").short('v'))
    }
}

fn flag(name: &'static str, help: &'static str) -> Arg {
    Arg::new(name)
        .long(name)
        .help(help)
        .action(ArgAction::SetTrue)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Options {
    pub is_dry_run: bool,
    pub is_root_requested: bool,
    pub is_verbose: bool,
}

impl Options {
    fn parse(
        operation: Operation,
        args: impl IntoIterator<Item = OsString>,
    ) -> Result<Self, clap::Error> {
        let command = operation.command();
        let name = OsString::from(command.get_name());
        let matches = command.try_get_matches_from(std::iter::once(name).chain(args))?;
        Ok(Self {
            is_dry_run: matches.get_flag(DRY_RUN),
            is_root_requested: matches.get_flag(ROOT),
            is_verbose: matches.get_flag(VERBOSE),
        })
    }
}

pub(crate) fn run(operation: Operation, args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let options = match Options::parse(operation, args) {
        Ok(options) => options,
        Err(error) => error.exit(),
    };
    super::execute(operation, options)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_options_require_dry_run_for_root_and_accept_both_verbose_flags() {
        for operation in [Operation::Install, Operation::Uninstall] {
            for verbose in ["-v", "--verbose"] {
                let args = ["--dry-run", "--root", verbose].map(OsString::from);
                assert_eq!(
                    Options::parse(operation, args).unwrap(),
                    Options {
                        is_dry_run: true,
                        is_root_requested: true,
                        is_verbose: true
                    },
                );
            }
            for invalid in ["--root", "--unknown", "file"] {
                assert!(Options::parse(operation, [invalid.into()]).is_err());
            }
        }
    }

    #[test]
    fn dispatch_leaves_score_and_service_arguments_to_main() {
        for command in [None, Some("score"), Some(crate::xdg::SYSTEMD_FLAG)] {
            assert_eq!(Operation::from_command(command.map(OsStr::new)), None);
        }
        assert_eq!(
            Operation::from_command(Some(OsStr::new(INSTALL))),
            Some(Operation::Install)
        );
        assert_eq!(
            Operation::from_command(Some(OsStr::new(UNINSTALL))),
            Some(Operation::Uninstall)
        );
    }
}
