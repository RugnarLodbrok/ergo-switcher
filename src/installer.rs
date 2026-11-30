mod cli;
mod command;
mod context;
mod files;
mod plan;
mod report;
mod systemd;

use std::process::ExitCode;

use cli::Options;
use command::System;
use context::{Paths, Source};
use plan::{InterruptHandler, Plan};
use report::{Report, Status};

pub(crate) use cli::{Operation, run};

fn execute(operation: Operation, options: Options) -> ExitCode {
    match run_plan(operation, options) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            Report::new(options).status("Start installer", Status::Failed);
            report::error(&error);
            ExitCode::FAILURE
        }
    }
}

fn run_plan(operation: Operation, options: Options) -> Result<bool, String> {
    let user = plan::invoking_user()?;
    let _interrupt =
        InterruptHandler::install().map_err(|error| format!("Cannot handle Ctrl+C: {error}"))?;
    let _lock = if options.is_dry_run {
        None
    } else {
        Some(plan::acquire_lock()?)
    };
    Ok(Plan::new(operation, options, user, Paths::from_environment(), &System).run(Source::open()))
}
