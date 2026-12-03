mod cli;
#[allow(dead_code)]
mod framework;
#[allow(dead_code)]
mod scenario;

use std::process::ExitCode;

pub(crate) use cli::{INSTALL, Operation, Options, UNINSTALL};

pub(crate) fn run(operation: Operation, options: Options) -> ExitCode {
    let mode = if options.is_dry_run {
        framework::Mode::DryRun
    } else {
        framework::Mode::Apply
    };
    let mut stdout = std::io::stdout();
    let mut stderr = std::io::stderr();
    let mut report = framework::report::ConsoleReport::for_stdout(mode, &mut stdout, &mut stderr);
    if scenario::execution::run_console(
        &scenario::entry::SystemHost,
        operation,
        options,
        &mut report,
        std::path::Path::new("/etc/systemd"),
    ) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
