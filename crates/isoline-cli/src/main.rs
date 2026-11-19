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
        /// Graph files or directories (default: the manifest's targets)
        paths: Vec<PathBuf>,
        /// Also measure tiling seams numerically (exit 1 if an output does not tile)
        #[arg(long)]
        seams: bool,
        #[command(flatten)]
        compile: CompileArgs,
        #[arg(long, value_enum, default_value_t)]
        message_format: MessageFormat,
    },
    /// Rebuild on change (debounced); keeps running through errors
    Watch(cmd::build::BuildArgs),
    /// Dump the optimised IR or the generated WGSL of a graph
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
    /// Write an isoline.toml and an example graph
    Init {
        /// Directory to initialise
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Launch the editor (the separate `isoline-editor` binary)
    Edit {
        /// Graph to open
        file: Option<PathBuf>,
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
    isoline_io::manifest::parse_size(s)
}

/// `isoline edit`: exec the editor binary that sits next to this one (or on PATH).
fn edit(file: Option<PathBuf>) -> u8 {
    let exe = format!("isoline-editor{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(&exe)))
        .filter(|p| p.is_file());
    let mut cmd = std::process::Command::new(sibling.unwrap_or_else(|| PathBuf::from(&exe)));
    if let Some(f) = file {
        cmd.arg(f);
    }
    match cmd.status() {
        Ok(s) => s.code().unwrap_or(1).clamp(0, 255) as u8,
        Err(e) => {
            eprintln!("error: could not start {exe}: {e} (is it installed?)");
            EXIT_IO
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let code = match cli.command {
        Command::Build(args) => cmd::build::run(&args),
        Command::Check {
            paths,
            seams,
            compile,
            message_format,
        } => cmd::check::run(&paths, &compile, seams, message_format),
        Command::Watch(args) => cmd::watch::run(&args),
        Command::Ir {
            file,
            emit,
            size,
            compile,
        } => cmd::ir::run(&file, emit, size, &compile),
        Command::Nodes { name, markdown } => cmd::nodes::run(name.as_deref(), markdown),
        Command::Init { dir } => cmd::init::run(&dir),
        Command::Edit { file } => edit(file),
    };
    ExitCode::from(code)
}
