//! `isoline-editor`: the terminal-styled editor (docs/design/editor.md).
//! Launch directly or via `isoline edit [FILE]`.

mod app;
mod bakeinfo;
mod canvas;
mod coderename;
mod colorpick;
mod commands;
mod complete;
mod doc;
mod droppos;
mod export;
mod files;
mod highlight;
mod instances;
mod keys;
mod layout;
mod nodecode;
mod palette;
mod passcache;
mod preview;
mod profile;
mod reload;
mod session;
#[cfg(test)]
mod stress;
mod theme;
mod thumbs;
mod widgets;

// The graph model and its text edits (#101), under their old paths.
use isoline_edit::{
    args, clip, graph, help, history, lines, pathops, placement, ports, quick, refactor,
};

use std::path::PathBuf;

/// The window and taskbar icon: `examples/logo.isoline`'s `icon` output (the
/// cream plate and its soft shadow on transparent, so the black parts show the
/// taskbar behind them) at
/// 256 px (CONTRIBUTING.md says how to regenerate it).
const ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");

fn main() -> eframe::Result {
    // Delete the copies a reinstall moved aside (#157); never fails.
    isoline_cli::install::sweep_own();
    let mut path = None;
    for a in std::env::args_os().skip(1) {
        match a.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "usage: isoline-editor [FILE.isoline]\n\nKeys: press ? inside the editor."
                );
                return Ok(());
            }
            Some("-V" | "--version") => {
                println!("isoline-editor {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => path = Some(PathBuf::from(a)),
        }
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("isoline")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([800.0, 500.0])
            .with_icon(
                eframe::icon_data::from_png_bytes(ICON_PNG).expect("the embedded icon is a PNG"),
            ),
        ..Default::default()
    };
    eframe::run_native(
        "isoline",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, path)))),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_is_a_256_px_png() {
        let icon = eframe::icon_data::from_png_bytes(super::ICON_PNG).unwrap();
        assert_eq!((icon.width, icon.height), (256, 256));
    }
}
