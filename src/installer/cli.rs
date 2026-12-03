use clap::{Arg, ArgAction, ArgMatches, Command};

pub(crate) const INSTALL: &str = "install";
pub(crate) const UNINSTALL: &str = "uninstall";
const DRY_RUN: &str = "dry-run";
const ROOT: &str = "root";
const VERBOSE: &str = "verbose";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Install,
    Uninstall,
}

impl Operation {
    pub(crate) fn command(self) -> Command {
        let (name, about) = match self {
            Self::Install => (INSTALL, "Install Ergo Switcher for the current user"),
            Self::Uninstall => (UNINSTALL, "Remove Ergo Switcher for the current user"),
        };
        Command::new(name)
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
pub(crate) struct Options {
    pub is_dry_run: bool,
    pub is_root_requested: bool,
    pub is_verbose: bool,
}

impl Options {
    pub(crate) fn from_matches(matches: &ArgMatches) -> Self {
        Self {
            is_dry_run: matches.get_flag(DRY_RUN),
            is_root_requested: matches.get_flag(ROOT),
            is_verbose: matches.get_flag(VERBOSE),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_options_require_dry_run_for_root_and_accept_both_verbose_flags() {
        for operation in [Operation::Install, Operation::Uninstall] {
            for verbose in ["-v", "--verbose"] {
                let matches = operation
                    .command()
                    .try_get_matches_from(["installer", "--dry-run", "--root", verbose])
                    .unwrap();
                assert_eq!(
                    Options::from_matches(&matches),
                    Options {
                        is_dry_run: true,
                        is_root_requested: true,
                        is_verbose: true
                    },
                );
            }
            for invalid in ["--root", "--unknown", "file"] {
                assert!(
                    operation
                        .command()
                        .try_get_matches_from(["installer", invalid])
                        .is_err()
                );
            }
        }
    }
}
