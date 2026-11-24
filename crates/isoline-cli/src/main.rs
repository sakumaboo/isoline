//! `isoline`: compile, check and bake procedural texture graphs, headless.

use std::process::ExitCode;

use clap::Parser;
use isoline_cli::cli::{Cli, run};

fn main() -> ExitCode {
    ExitCode::from(run(Cli::parse()))
}
