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
    /// Override a param (repeatable): --param scale=8
    #[arg(long = "param", value_name = "NAME=VALUE", value_parser = parse_param)]
    pub params: Vec<(String, f64)>,
    /// Global seed mixed into every node
    #[arg(long)]
    pub seed: Option<i64>,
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
