//! `isoline-editor`: the terminal-styled editor (docs/DESIGN.md §14).
//! Launch directly or via `isoline edit [FILE]`.

mod app;
mod args;
mod canvas;
mod clip;
mod colorpick;
mod commands;
mod complete;
mod doc;
mod export;
mod files;
mod graph;
mod help;
mod highlight;
mod history;
mod instances;
mod keys;
mod layout;
mod lines;
mod nodecode;
mod palette;
mod pathops;
mod placement;
mod ports;
mod preview;
mod profile;
mod quick;
mod refactor;
mod reload;
#[cfg(test)]
mod stress;
mod theme;
mod thumbs;
mod widgets;
mod wiring;

use std::path::PathBuf;

fn main() -> eframe::Result {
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
            .with_min_inner_size([800.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "isoline",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, path)))),
    )
}
