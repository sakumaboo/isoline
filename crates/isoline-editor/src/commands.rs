//! `:` commands and the command palette.

use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewBackend {
    Cpu,
    Gpu,
    /// The GPU when one is available, else the CPU (the default, as in the
    /// CLI). A param drag on the GPU only rewrites its uniform buffer
    /// (docs/design/compiler.md).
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
    /// `:size N`, `:size WxH` or `:size W:H`: the preview size (#148).
    Size(PreviewSize),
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

/// The largest preview side (each axis).
pub const MAX_PREVIEW: u32 = 4096;

/// What `:size` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewSize {
    /// `N` or `WxH`: these pixels.
    Exact(u32, u32),
    /// `W:H`: this aspect, keeping the preview's longer side.
    Aspect(u32, u32),
}

impl PreviewSize {
    /// The preview's new `(W, H)`, from its current size `now`: each side
    /// between 1 and [`MAX_PREVIEW`]. An aspect keeps the longer side of
    /// `now` (512² at `2:1` is 512×256, at `1:2` 256×512).
    pub fn resolve(self, now: (u32, u32)) -> (u32, u32) {
        let clamp = |n: u32| n.clamp(1, MAX_PREVIEW);
        match self {
            PreviewSize::Exact(w, h) => (clamp(w), clamp(h)),
            PreviewSize::Aspect(a, b) => {
                let long = u64::from(clamp(now.0.max(now.1)));
                let (a, b) = (u64::from(a.max(1)), u64::from(b.max(1)));
                let side = |x: u64, y: u64| clamp(((long * x + y / 2) / y) as u32);
                if a >= b {
                    (long as u32, side(b, a))
                } else {
                    (side(a, b), long as u32)
                }
            }
        }
    }
}

/// `"512"`, `"512x256"` or `"2:1"` as a [`PreviewSize`].
pub fn parse_preview_size(s: &str) -> Result<PreviewSize, String> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once(':') {
        let n = |t: &str| t.trim().parse::<u32>().ok().filter(|n| *n > 0);
        return match (n(a), n(b)) {
            (Some(a), Some(b)) => Ok(PreviewSize::Aspect(a, b)),
            _ => Err(format!("`{s}` is not an aspect: write W:H, such as 2:1")),
        };
    }
    let (w, h) = isoline_io::manifest::parse_size(s)?;
    Ok(PreviewSize::Exact(w, h))
}

/// `512²` for a square size, else `512×256`: how the editor shows a size.
pub fn size_label((w, h): (u32, u32)) -> String {
    if w == h {
        format!("{w}²")
    } else {
        format!("{w}×{h}")
    }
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
    ("size 512x256", "preview at 512×256 (2:1)"),
    ("size 2:1", "preview at 2:1, keeping the longer side"),
    ("size 1:1", "preview square, keeping the longer side"),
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
        "size" => Command::Size(parse_preview_size(
            arg.ok_or("usage: :size N, :size WxH or :size W:H")?,
        )?),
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
        assert_eq!(
            parse(":size 256").unwrap(),
            Command::Size(PreviewSize::Exact(256, 256))
        );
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

    /// `:size` takes a non-square size and an aspect (#148): `WxH` as
    /// given, `W:H` from the preview's longer side, each side clamped.
    #[test]
    fn preview_sizes() {
        let size = |a: &str| match parse(&format!(":size {a}")).unwrap() {
            Command::Size(s) => s,
            c => panic!("{c:?}"),
        };
        assert_eq!(size("512x256"), PreviewSize::Exact(512, 256));
        assert_eq!(size("2:1"), PreviewSize::Aspect(2, 1));
        assert_eq!(size("512x256").resolve((64, 64)), (512, 256));
        assert_eq!(size("2:1").resolve((512, 512)), (512, 256));
        assert_eq!(size("1:2").resolve((512, 512)), (256, 512));
        assert_eq!(size("16:9").resolve((1024, 512)), (1024, 576));
        assert_eq!(size("1:1").resolve((512, 256)), (512, 512));
        assert_eq!(size("9000x2").resolve((1, 1)), (MAX_PREVIEW, 2));
        assert_eq!(size("1000:1").resolve((512, 512)), (512, 1));
        for bad in [":size", ":size 2:0", ":size a:b", ":size 0x5", ":size 2:"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert_eq!(size_label((512, 512)), "512²");
        assert_eq!(size_label((512, 256)), "512×256");
    }
}
