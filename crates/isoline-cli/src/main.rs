//! `isoline`: compile, check and bake procedural texture graphs, headless.

use std::process::ExitCode;

use clap::Parser;
use isoline_cli::cli::{Cli, run};

fn main() -> ExitCode {
    // Delete the copies a reinstall moved aside (#157); never fails.
    isoline_cli::install::sweep_own();
    // On a thread with room: clap's command tree, built in one deep call,
    // outgrows Windows' 1 MiB main-thread stack in debug builds.
    let code = std::thread::Builder::new()
        .name("isoline".into())
        .stack_size(16 << 20)
        .spawn(|| run(Cli::parse()))
        .expect("start the main thread")
        .join()
        .unwrap_or(isoline_cli::EXIT_IO);
    ExitCode::from(code)
}
