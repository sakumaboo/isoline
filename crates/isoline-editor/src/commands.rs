//! `:` commands and the command palette.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewBackend {
    Cpu,
    Gpu,
    /// The GPU when one is available, else the CPU (the default, as in the
    /// CLI). A param drag on the GPU only rewrites its uniform buffer
    /// (docs/DESIGN.md §5.2, open question 18).
    Auto,
}

impl PreviewBackend {
    pub fn name(self) -> &'static str {
        match self {
            PreviewBackend::Cpu => "cpu",
            PreviewBackend::Gpu => "gpu",
            PreviewBackend::Auto => "auto",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// `:w [FILE]`
    Write(Option<PathBuf>),
    /// `:e[!] FILE`
    Edit { path: PathBuf, force: bool },
    /// `:q[!]`
    Quit { force: bool },
    /// `:wq` / `:x`
    WriteQuit,
    /// `:bake [SIZE]`: full-resolution bake to disk via the CLI build path.
    Bake(Option<(u32, u32)>),
    /// `:export`: File → Export… (#64).
    Export,
    /// `:size N`: preview size.
    Size(u32),
    /// `:backend cpu|gpu|auto`: preview backend.
    Backend(PreviewBackend),
    /// `:tile 1|2|3`
    Tile(u32),
    /// `:fmt`
    Fmt,
    /// `:help`
    Help,
    /// `:cancel`: stop the running preview bake at its next pass (#79).
    Cancel,
    /// `:gpu-reset`: drop the preview's GPU device and pipelines and open a
    /// new one (#125).
    GpuReset,
    /// `:paths relative|absolute`: every path argument (#99).
    Paths(isoline_lang::paths::Mode),
    /// `:path relative|absolute|browse`: the path string under the cursor
    /// (#99); `None` browses.
    Path(Option<isoline_lang::paths::Mode>),
}

/// Palette entries: (command text, description).
pub const PALETTE: &[(&str, &str)] = &[
    ("w", "save the graph"),
    (
        "bake",
        "bake every output to disk (same path as `isoline build`)",
    ),
    (
        "export",
        "export textures: folder, size, formats (File → Export…)",
    ),
    ("fmt", "format the graph (also done on save)"),
    ("tile 1", "preview a single tile"),
    ("tile 2", "preview 2×2 tiles (spot seams)"),
    ("tile 3", "preview 3×3 tiles"),
    ("size 256", "preview at 256²"),
    ("size 512", "preview at 512²"),
    ("size 1024", "preview at 1024²"),
    ("backend cpu", "preview on the CPU (deterministic; default)"),
    ("backend gpu", "preview on the GPU (faster at large sizes)"),
    (
        "cancel",
        "stop a long preview bake between passes (keeps the last image)",
    ),
    (
        "gpu-reset",
        "reset the GPU: open a new device (slow bakes, a lost device)",
    ),
    ("help", "keys and commands"),
    ("q", "quit"),
];

pub fn parse(input: &str) -> Result<Command, String> {
    let input = input.trim().trim_start_matches(':').trim();
    let (cmd, arg) = match input.split_once(char::is_whitespace) {
        Some((c, a)) => (c, Some(a.trim()).filter(|a| !a.is_empty())),
        None => (input, None),
    };
    let size = |a: &str| isoline_io::manifest::parse_size(a);
    Ok(match cmd {
        "w" | "write" => Command::Write(arg.map(PathBuf::from)),
        "e" | "edit" | "e!" | "edit!" => Command::Edit {
            path: PathBuf::from(arg.ok_or("usage: :e FILE")?),
            force: cmd.ends_with('!'),
        },
        "q" | "quit" => Command::Quit { force: false },
        "q!" | "quit!" => Command::Quit { force: true },
        "wq" | "x" => Command::WriteQuit,
        "bake" => Command::Bake(arg.map(size).transpose()?),
        "export" => Command::Export,
        "size" => {
            let (w, h) = size(arg.ok_or("usage: :size N")?)?;
            if w != h {
                return Err("the preview is square; use :size N".into());
            }
            Command::Size(w.min(4096))
        }
        "backend" => match arg {
            Some("cpu") => Command::Backend(PreviewBackend::Cpu),
            Some("gpu") => Command::Backend(PreviewBackend::Gpu),
            Some("auto") => Command::Backend(PreviewBackend::Auto),
            _ => return Err("usage: :backend cpu|gpu|auto".into()),
        },
        "tile" => match arg.and_then(|a| a.parse::<u32>().ok()) {
            Some(n @ 1..=3) => Command::Tile(n),
            _ => return Err("usage: :tile 1|2|3".into()),
        },
        "fmt" => Command::Fmt,
        "help" | "h" => Command::Help,
        "cancel" => Command::Cancel,
        "gpu-reset" => Command::GpuReset,
        "paths" => match arg.and_then(isoline_lang::paths::Mode::parse) {
            Some(m) => Command::Paths(m),
            None => return Err("usage: :paths relative|absolute".into()),
        },
        "path" => match arg {
            Some("browse") => Command::Path(None),
            Some(a) => match isoline_lang::paths::Mode::parse(a) {
                Some(m) => Command::Path(Some(m)),
                None => return Err("usage: :path relative|absolute|browse".into()),
            },
            None => return Err("usage: :path relative|absolute|browse".into()),
        },
        "" => return Err(String::new()),
        other => return Err(format!("unknown command `:{other}` (try :help)")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        use isoline_lang::paths::Mode;
        assert_eq!(
            parse(":paths relative").unwrap(),
            Command::Paths(Mode::Relative)
        );
        assert_eq!(parse(":paths abs").unwrap(), Command::Paths(Mode::Absolute));
        assert_eq!(parse(":path browse").unwrap(), Command::Path(None));
        assert_eq!(
            parse(":path absolute").unwrap(),
            Command::Path(Some(Mode::Absolute))
        );
        assert!(parse(":paths sideways").is_err() && parse(":path").is_err());
        assert_eq!(parse(":w").unwrap(), Command::Write(None));
        assert_eq!(parse(":cancel").unwrap(), Command::Cancel);
        assert_eq!(parse(":gpu-reset").unwrap(), Command::GpuReset);
        assert_eq!(
            parse("w out/x.isoline").unwrap(),
            Command::Write(Some("out/x.isoline".into()))
        );
        assert_eq!(parse(":q!").unwrap(), Command::Quit { force: true });
        assert_eq!(
            parse(":bake 2048").unwrap(),
            Command::Bake(Some((2048, 2048)))
        );
        assert_eq!(parse(":bake").unwrap(), Command::Bake(None));
        assert_eq!(parse(":size 256").unwrap(), Command::Size(256));
        assert_eq!(
            parse(":backend gpu").unwrap(),
            Command::Backend(PreviewBackend::Gpu)
        );
        assert_eq!(
            parse(":backend auto").unwrap(),
            Command::Backend(PreviewBackend::Auto)
        );
        assert!(parse(":backend vulkan").is_err());
        assert!(parse(":tile 4").is_err());
        assert!(
            parse(":frobnicate")
                .unwrap_err()
                .contains("unknown command")
        );
        assert!(matches!(
            parse(":e! a.isoline").unwrap(),
            Command::Edit { force: true, .. }
        ));
    }

    #[test]
    fn palette_entries_parse() {
        for (c, _) in PALETTE {
            assert!(parse(c).is_ok(), "{c}");
        }
    }
}
