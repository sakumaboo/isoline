//! `isoline`: compile, check and bake procedural texture graphs, headless.

use std::process::ExitCode;

use clap::Parser;
use isoline_cli::cli::{Cli, run};

fn main() -> ExitCode {
    // Delete the copies a reinstall moved aside (#157); never fails.
    isoline_cli::install::sweep_own();
    ExitCode::from(run(Cli::parse()))
}
