//! The `isoline` command tree (clap) and its dispatch: `main` parses the
//! process's arguments with it, and `isoline mcp` derives its tools from it
//! and runs them through [`run`].

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::term::MessageFormat;
use crate::{CompileArgs, EXIT_IO, cmd, parse_size};

#[derive(Parser)]
#[command(
    name = "isoline",
    version,
    about = "Math-first procedural textures and SDFs, as code.",
    max_term_width = 100
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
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
    /// Rewrite graphs in canonical form (idempotent; keeps comments)
    Fmt {
        /// Graph files or directories (default: the manifest's targets)
        paths: Vec<PathBuf>,
        /// Don't write; exit 1 if any file is not formatted
        #[arg(long)]
        check: bool,
        /// Also rewrite every path argument (`image("…")`) relative to the
        /// graph's folder or absolute (#99). A file on another drive stays
        /// absolute.
        #[arg(long = "paths", value_enum)]
        path_mode: Option<cmd::fmt::PathMode>,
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
    /// List builtins, or a graph file's blocks and fns; show one's signature and docs
    Nodes(cmd::nodes::NodesArgs),
    /// Inspect and edit a graph as the editor does (for scripts and agents)
    Graph(cmd::graph::GraphArgs),
    /// Drive the running editor from outside (a script, an agent, …): see
    /// what the user sees, point things out, drive the view (graph … --live
    /// edits)
    Session(cmd::session::SessionArgs),
    /// Run the language server on stdin/stdout (for VS Code, Neovim, Zed, …)
    Lsp,
    /// Write an isoline.toml and an example graph
    Init {
        /// Directory to initialise
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Serve the commands above to an MCP client (Claude Code, Claude
    /// Desktop, …) over stdin/stdout, and the running editor through them
    Mcp,
    /// Launch the editor (the separate `isoline-editor` binary)
    Edit {
        /// Graph to open
        file: Option<PathBuf>,
    },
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

/// `isoline lsp`: the language server (#102) on stdin/stdout, reading
/// `image()` inputs like every other command.
fn lsp() -> u8 {
    match isoline_lsp::stdio(Some(crate::image_loader())) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: isoline lsp: {e}");
            1
        }
    }
}

/// Run a parsed command line; the exit code.
pub fn run(cli: Cli) -> u8 {
    match cli.command {
        Command::Build(args) => cmd::build::run(&args),
        Command::Check {
            paths,
            seams,
            compile,
            message_format,
        } => cmd::check::run(&paths, &compile, seams, message_format),
        Command::Fmt {
            paths,
            check,
            path_mode,
            message_format,
        } => cmd::fmt::run(&paths, check, path_mode, message_format),
        Command::Watch(args) => cmd::watch::run(&args),
        Command::Ir {
            file,
            emit,
            size,
            compile,
        } => cmd::ir::run(&file, emit, size, &compile),
        Command::Nodes(args) => cmd::nodes::run(&args),
        Command::Graph(args) => cmd::graph::run(&args),
        Command::Session(args) => cmd::session::run(&args),
        Command::Lsp => lsp(),
        Command::Init { dir } => cmd::init::run(&dir),
        Command::Mcp => crate::mcp::stdio(),
        Command::Edit { file } => edit(file),
    }
}
