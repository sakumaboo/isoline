//! The `isoline` command-line tool as a library, so the editor can reuse the
//! exact build path (`cmd::build`) behind its `:bake` command.

/// `print!` through [`out::stdout`], so `isoline mcp` can capture it.
macro_rules! out {
    ($($t:tt)*) => { $crate::out::stdout(&format!($($t)*)) };
}
/// `println!` through [`out::stdout`].
macro_rules! outln {
    () => { $crate::out::stdout("
") };
    ($($t:tt)*) => { $crate::out::stdout(&format!("{}
", format_args!($($t)*))) };
}
/// `eprintln!` through [`out::stderr`].
macro_rules! errln {
    ($($t:tt)*) => { $crate::out::stderr(&format!("{}
", format_args!($($t)*))) };
}

pub mod cli;
pub mod cmd;
pub mod install;
pub mod mcp;
pub mod out;
pub mod term;

/// Exit codes (see docs/guides/cli.md).
pub const EXIT_DIAGNOSTICS: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_IO: u8 = 3;

#[derive(clap::Args, Clone, Debug, Default)]
pub struct CompileArgs {
    /// Override a param (repeatable): --param scale=8, --param offset=0.1,0.0,
    /// --param tint=#ffcd75
    #[arg(long = "param", value_name = "NAME=VALUE", value_parser = parse_param)]
    pub params: Vec<(String, Vec<f64>)>,
    /// Global seed mixed into every node
    #[arg(long)]
    pub seed: Option<i64>,
}

/// `NAME=VALUE`, the value as [`isoline_lang::parse_param_value`] reads it.
pub fn parse_param(s: &str) -> Result<(String, Vec<f64>), String> {
    let (k, v) = s
        .split_once('=')
        .ok_or_else(|| format!("expected NAME=VALUE, got `{s}`"))?;
    Ok((k.trim().to_string(), isoline_lang::parse_param_value(v)?))
}

/// The image loader of this process (docs/design/compiler.md): one cache of
/// decoded image inputs, shared by every compile, so `watch` and the editor
/// decode a file again only after it changes.
pub fn image_loader() -> std::sync::Arc<isoline_io::FileLoader> {
    static LOADER: std::sync::OnceLock<std::sync::Arc<isoline_io::FileLoader>> =
        std::sync::OnceLock::new();
    LOADER.get_or_init(Default::default).clone()
}

/// How a graph at `graph` reads its image inputs: relative to its folder,
/// through [`image_loader`].
pub fn images_for(graph: Option<&std::path::Path>) -> isoline_lang::Images {
    let dir = graph
        .and_then(std::path::Path::parent)
        .map(|d| {
            if d.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                d
            }
        })
        .map(std::path::Path::to_path_buf);
    isoline_lang::Images::new(dir, image_loader())
}

pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    isoline_io::manifest::parse_size(s)
}
