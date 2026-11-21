//! The `isoline` command-line tool as a library, so the editor can reuse the
//! exact build path (`cmd::build`) behind its `:bake` command.

pub mod cmd;
pub mod term;

/// Exit codes (see docs/DESIGN.md §13).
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

pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    isoline_io::manifest::parse_size(s)
}
