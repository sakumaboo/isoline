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
        /// Graph files or directories (default: the manifest's targets); with
        /// --live, at most one FILE: the editor that has it open
        paths: Vec<PathBuf>,
        /// Also measure tiling seams numerically (exit 1 if an output does not tile)
        #[arg(long)]
        seams: bool,
        /// With --seams: the size to measure at, N or WxH (non-square works)
        #[arg(long, default_value = "256", value_parser = parse_size, requires = "seams")]
        size: (u32, u32),
        /// Check the running editor's buffer (unsaved edits included)
        /// instead of files
        #[arg(long)]
        live: bool,
        /// With --live: the editor, by pid or file (default: the one with
        /// FILE open, else the only one)
        #[arg(long, value_name = "PID|FILE", requires = "live")]
        session: Option<String>,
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
        /// graph's folder or absolute. A file on another drive stays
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
    /// Reinstall isoline from a clone of the repository, even while `isoline
    /// mcp`, `isoline lsp` or the editor runs: move the installed binaries
    /// aside, then `cargo install` them again
    SelfUpdate {
        /// The repository to install from
        #[arg(long, value_name = "REPO", default_value = ".")]
        from: PathBuf,
        /// Install only `isoline`, not `isoline-editor`
        #[arg(long)]
        no_editor: bool,
        /// More arguments for `cargo install` (`--locked`, `--debug`, …)
        #[arg(last = true, value_name = "CARGO_ARGS")]
        cargo_args: Vec<String>,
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
    // A reinstall while the server runs (#157): say so once.
    let watch = crate::install::BinaryWatch::current();
    let stale = || {
        let w = watch.as_ref()?;
        w.stale().then(|| {
            w.notice(
                "language server",
                "Restart the language server (VS Code: \"isoline: Restart Language Server\").",
            )
        })
    };
    match isoline_lsp::stdio_with(Some(crate::image_loader()), &stale) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: isoline lsp: {e}");
            1
        }
    }
}

/// The command reference as Markdown, `docs/reference/cli.md`: every
/// command's `--help`, in tree order. A test fails when the committed copy
/// is stale.
pub fn markdown_reference() -> String {
    use clap::CommandFactory;

    /// Every visible command under `cmd`, depth first, with `cmd` itself.
    fn walk(cmd: &clap::Command, out: &mut Vec<clap::Command>) {
        out.push(cmd.clone());
        for sub in cmd.get_subcommands() {
            if !sub.is_hide_set() && sub.get_name() != "help" {
                walk(sub, out);
            }
        }
    }

    let mut root = Cli::command().term_width(100);
    root.build();
    let mut cmds = Vec::new();
    walk(&root, &mut cmds);

    let mut s = String::from(
        "# CLI commands\n\n\
         <!-- Generated from the `isoline` command tree; do not edit by hand. A test fails\n     \
         when this file is out of date: regenerate it with\n     \
         `ISOLINE_BLESS=1 cargo test -p isoline-cli cli_doc`. -->\n\n\
         Every `isoline` command with its arguments and flags, as `isoline COMMAND --help`\n\
         prints them. [Baking from the command line](../guides/cli.md) explains how to use\n\
         them, and [Scripts and agents](../guides/agents.md) covers `graph`, `session`\n\
         and `mcp`. Every command exits with 0 (success), 1 (diagnostics), 2 (usage) or\n\
         3 (I/O or GPU failure).\n\n",
    );
    for c in &cmds[1..] {
        let name = c.get_bin_name().unwrap_or(c.get_name());
        let depth = name.split(' ').count() - 2;
        let about = c.get_about().map(|a| a.to_string()).unwrap_or_default();
        let about = about.lines().next().unwrap_or_default();
        s.push_str(&format!(
            "{}- [`{name}`](#{}): {about}\n",
            "  ".repeat(depth),
            name.replace(' ', "-")
        ));
    }
    for mut c in cmds {
        let name = c.get_bin_name().unwrap_or(c.get_name()).to_string();
        let help = c.render_long_help().to_string();
        let help: Vec<&str> = help.lines().map(str::trim_end).collect();
        s.push_str(&format!(
            "\n## {name}\n\n```text\n{}\n```\n",
            help.join("\n").trim_matches('\n')
        ));
    }
    s
}

/// Run a parsed command line; the exit code.
pub fn run(cli: Cli) -> u8 {
    match cli.command {
        Command::Build(args) => cmd::build::run(&args),
        Command::Check {
            paths,
            seams,
            size,
            live,
            session,
            compile,
            message_format,
        } => cmd::check::run(
            &paths,
            &compile,
            seams.then_some(size),
            &cmd::graph::Live { live, session },
            message_format,
        ),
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
        Command::SelfUpdate {
            from,
            no_editor,
            cargo_args,
        } => crate::install::self_update(&from, !no_editor, &cargo_args),
    }
}

#[cfg(test)]
mod tests {
    /// docs/reference/cli.md is generated from the command tree; keep them
    /// in sync. Regenerate with `ISOLINE_BLESS=1 cargo test -p isoline-cli cli_doc`.
    #[test]
    fn cli_doc_is_up_to_date() {
        let path =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/cli.md");
        let want = super::markdown_reference();
        if std::env::var_os("ISOLINE_BLESS").is_some() {
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == want,
            "docs/reference/cli.md is stale: run `ISOLINE_BLESS=1 cargo test -p isoline-cli cli_doc`"
        );
    }
}
