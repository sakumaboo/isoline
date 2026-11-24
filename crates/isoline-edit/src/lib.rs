//! `isoline-edit`: the graph model and the structural text edits of an
//! isoline file, shared by the editor and the CLI's `isoline graph`
//! (docs/design/editor.md).
//!
//! Everything here is pure: a function takes the source text (and its
//! parse or compile) and returns new text, so an edit made from the editor's
//! canvas and the same edit made from the command line give the same bytes.
//! The editor's GUI (egui) stays out of this crate.

pub mod actions;
pub mod args;
pub mod clip;
pub mod complete;
pub mod doc;
#[doc(hidden)]
pub mod fixtures;
pub mod graph;
pub mod help;
pub mod history;
pub mod instances;
pub mod lines;
pub mod literal;
pub mod palette;
pub mod passes;
pub mod pathops;
pub mod placement;
pub mod ports;
pub mod quick;
pub mod refactor;
pub mod region;
pub mod wiring;
