//! `isoline`: compile, check and bake procedural texture graphs, headless.

mod cmd;
mod term;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use term::MessageFormat;

/// Exit codes (see docs/DESIGN.md §13).
pub const EXIT_DIAGNOSTICS: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_IO: u8 = 3;

#[derive(Parser)]
#[command(
    name = "isoline",
    version,
    about = "Math-first procedural textures and SDFs, as code.",
    max_term_width = 100
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(clap::Args, Clone, Debug, Default)]
pub struct CompileArgs {
    /// Override a param (repeatable): --param scale=8
    #[arg(long = "param", value_name = "NAME=VALUE", value_parser = parse_param)]
    pub params: Vec<(String, f64)>,
    /// Global seed mixed into every node
    #[arg(long)]
    pub seed: Option<i64>,
}

#[derive(Subcommand)]
enum Command {
    /// Bake graphs to image files
    Build(cmd::build::BuildArgs),
    /// Parse and type-check graphs, print diagnostics (no bake)
    Check {
        /// Graph files or directories
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        #[command(flatten)]
        compile: CompileArgs,
        #[arg(long, value_enum, default_value_t)]
        message_format: MessageFormat,
    },
    /// Dump the optimised IR of a graph
    Ir {
        file: PathBuf,
        /// What to print
        #[arg(long, value_enum, default_value_t)]
        emit: cmd::ir::Emit,
        /// Texture size the program is compiled for (affects `texel`)
        #[arg(long, default_value = "1024", value_parser = parse_size)]
        size: (u32, u32),
        #[command(flatten)]
        compile: CompileArgs,
    },
    /// List builtins, or show one builtin's signature and documentation
    Nodes {
        name: Option<String>,
        /// Print the catalogue as Markdown (for docs)
        #[arg(long)]
        markdown: bool,
    },
}

pub fn parse_param(s: &str) -> Result<(String, f64), String> {
    let (k, v) = s
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=VALUE, got `{s}`"))?;
    let v = match v.trim() {
        "true" => 1.0,
        "false" => 0.0,
        t => t
            .parse::<f64>()
            .map_err(|_| format!("`{t}` is not a number"))?,
    };
    Ok((k.trim().to_string(), v))
}

pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let parse = |t: &str| {
        t.trim()
            .parse::<u32>()
            .ok()
            .filter(|&n| (1..=16384).contains(&n))
            .ok_or_else(|| format!("invalid size `{t}` (expected 1..=16384)"))
    };
    match s.split_once(['x', 'X', '×']) {
        Some((w, h)) => Ok((parse(w)?, parse(h)?)),
        None => {
            let n = parse(s)?;
            Ok((n, n))
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Build(args) => cmd::build::run(&args),
        Command::Check {
            paths,
            compile,
            message_format,
        } => cmd::check::run(&paths, &compile, message_format),
        Command::Ir {
            file,
            emit,
            size,
            compile,
        } => cmd::ir::run(&file, emit, size, &compile),
        Command::Nodes { name, markdown } => cmd::nodes::run(name.as_deref(), markdown),
    };
    ExitCode::from(code)
}
