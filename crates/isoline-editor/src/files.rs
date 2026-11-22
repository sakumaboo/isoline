//! The File menu and its shortcuts (#48): New, Open…, Save, Save As…,
//! Export… (#64), Exit.
//! The pure parts (which key runs what, which ops ask first, file names)
//! live here; `App` runs them.

use std::path::{Path, PathBuf};

use egui::{Key, Modifiers};

/// The extension the native dialogs filter on and Save As adds.
pub const EXT: &str = "isoline";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    New,
    Open,
    Save,
    SaveAs,
    /// File → Export… (#64), see [`crate::export`].
    Export,
    Exit,
}

impl Op {
    /// In menu order.
    pub const ALL: [Op; 6] = [
        Op::New,
        Op::Open,
        Op::Save,
        Op::SaveAs,
        Op::Export,
        Op::Exit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Op::New => "New",
            Op::Open => "Open…",
            Op::Save => "Save",
            Op::SaveAs => "Save As…",
            Op::Export => "Export…",
            Op::Exit => "Exit",
        }
    }

    /// The shortcut. `Modifiers::COMMAND` is Ctrl (⌘ on macOS).
    pub fn key(self) -> (Modifiers, Key) {
        match self {
            Op::New => (Modifiers::COMMAND, Key::N),
            Op::Open => (Modifiers::COMMAND, Key::O),
            Op::Save => (Modifiers::COMMAND, Key::S),
            Op::SaveAs => (Modifiers::COMMAND | Modifiers::SHIFT, Key::S),
            // Ctrl+E shows or hides the code pane.
            Op::Export => (Modifiers::COMMAND | Modifiers::SHIFT, Key::E),
            Op::Exit => (Modifiers::COMMAND, Key::Q),
        }
    }

    /// The shortcut as the menu shows it.
    pub fn shortcut(self) -> String {
        let (m, k) = self.key();
        let mut s = String::from("Ctrl+");
        if m.shift {
            s.push_str("Shift+");
        }
        s.push_str(k.name());
        s
    }

    /// Whether the op throws the buffer away, so a dirty one asks to save,
    /// discard or cancel first.
    pub fn asks_first(self) -> bool {
        matches!(self, Op::New | Op::Open | Op::Exit)
    }

    /// Consume this frame's File shortcut, if any. Ops with more modifiers
    /// go first: `consume_key` ignores an extra Shift, so Ctrl+S would
    /// otherwise eat Ctrl+Shift+S (and Ctrl+E, run after this, Ctrl+Shift+E).
    pub fn consume(input: &mut egui::InputState) -> Option<Op> {
        let mut ops = Op::ALL;
        ops.sort_by_key(|op| std::cmp::Reverse(op.key().0.shift));
        ops.into_iter().find(|op| {
            let (m, k) = op.key();
            input.consume_key(m, k)
        })
    }
}

/// The answer to "save changes?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Save,
    Discard,
    Cancel,
}

impl Choice {
    pub const ALL: [Choice; 3] = [Choice::Save, Choice::Discard, Choice::Cancel];

    pub fn label(self) -> &'static str {
        match self {
            Choice::Save => "Save",
            Choice::Discard => "Discard",
            Choice::Cancel => "Cancel",
        }
    }
}

/// What a key does in "save changes?" (#58), when `focused` is the button
/// with keyboard focus (moved there with Tab): Enter and Space press the
/// focused button; with none focused, Enter saves. Esc always cancels.
pub fn key_choice(key: Key, focused: Option<Choice>) -> Option<Choice> {
    match key {
        Key::Escape => Some(Choice::Cancel),
        Key::Enter => Some(focused.unwrap_or(Choice::Save)),
        Key::Space => focused,
        _ => None,
    }
}

/// Save As keeps the name typed in the dialog, adding `.isoline` when it
/// has no extension (some platforms' dialogs don't add it).
pub fn with_ext(path: PathBuf) -> PathBuf {
    if path.extension().is_some() {
        path
    } else {
        path.with_extension(EXT)
    }
}

/// The window title: the file name, `[+]` while there are unsaved changes,
/// and `[deleted on disk]` when the file went away (#103).
pub fn title(name: &str, dirty: bool, deleted: bool) -> String {
    format!(
        "isoline — {name}{}{}",
        if dirty { " [+]" } else { "" },
        if deleted { " [deleted on disk]" } else { "" }
    )
}

/// The folder a dialog opens in: the open file's.
pub fn dialog_dir(path: Option<&Path>) -> Option<PathBuf> {
    path?
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// The native dialog for a path argument (#99), filtered to `exts`,
/// starting in `dir`. `None` if cancelled.
pub fn pick_file(dir: Option<&Path>, exts: &[&str]) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new().set_title("Choose a file");
    if !exts.is_empty() {
        d = d.add_filter(exts.join(", "), exts);
    }
    d = d.add_filter("all files", &["*"]);
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        // The Windows dialog wants `\`; paths in a graph use `/`.
        let native = dir
            .to_string_lossy()
            .replace('/', std::path::MAIN_SEPARATOR_STR);
        d = d.set_directory(native);
    }
    d.pick_file()
}

/// The native Open dialog, filtered to `*.isoline`. `None` if cancelled.
pub fn pick_open(current: Option<&Path>) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new()
        .set_title("Open graph")
        .add_filter("isoline graph", &[EXT])
        .add_filter("all files", &["*"]);
    if let Some(dir) = dialog_dir(current) {
        d = d.set_directory(dir);
    }
    d.pick_file()
}

/// The native Save As dialog, filtered to `*.isoline`. `None` if cancelled.
pub fn pick_save(current: Option<&Path>, name: &str) -> Option<PathBuf> {
    let mut d = rfd::FileDialog::new()
        .set_title("Save graph as")
        .add_filter("isoline graph", &[EXT])
        .set_file_name(name);
    if let Some(dir) = dialog_dir(current) {
        d = d.set_directory(dir);
    }
    d.save_file().map(with_ext)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_are_distinct_and_leave_the_editor_keys_alone() {
        let keys: Vec<_> = Op::ALL.iter().map(|o| o.key()).collect();
        for (i, a) in keys.iter().enumerate() {
            assert!(!keys[i + 1..].contains(a), "{a:?} bound twice");
        }
        // Ctrl+D duplicate, Ctrl+Z / Ctrl+Y / Ctrl+R undo and redo,
        // Ctrl+P palette, Ctrl+E code pane.
        for taken in [Key::D, Key::Z, Key::Y, Key::R, Key::P, Key::E] {
            assert!(
                !keys.contains(&(Modifiers::COMMAND, taken)),
                "{taken:?} clashes"
            );
        }
        let shown: Vec<_> = Op::ALL.iter().map(|o| o.shortcut()).collect();
        assert_eq!(
            shown,
            [
                "Ctrl+N",
                "Ctrl+O",
                "Ctrl+S",
                "Ctrl+Shift+S",
                "Ctrl+Shift+E",
                "Ctrl+Q"
            ]
        );
    }

    fn press(modifiers: Modifiers, key: Key) -> Option<Op> {
        let ctx = egui::Context::default();
        let mut got = None;
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            got = ui.ctx().input_mut(Op::consume);
        });
        out.textures_delta.clear();
        got
    }

    #[test]
    fn consume_picks_the_most_specific_op() {
        let ctrl = Modifiers::COMMAND;
        assert_eq!(press(ctrl | Modifiers::SHIFT, Key::S), Some(Op::SaveAs));
        assert_eq!(press(ctrl | Modifiers::SHIFT, Key::E), Some(Op::Export));
        assert_eq!(press(ctrl, Key::E), None);
        assert_eq!(press(ctrl, Key::S), Some(Op::Save));
        assert_eq!(press(ctrl, Key::N), Some(Op::New));
        assert_eq!(press(ctrl, Key::O), Some(Op::Open));
        assert_eq!(press(ctrl, Key::Q), Some(Op::Exit));
        assert_eq!(press(Modifiers::NONE, Key::S), None);
        assert_eq!(press(ctrl, Key::D), None);
    }

    #[test]
    fn only_ops_that_drop_the_buffer_ask() {
        let ask: Vec<_> = Op::ALL.into_iter().filter(|o| o.asks_first()).collect();
        assert_eq!(ask, [Op::New, Op::Open, Op::Exit]);
    }

    #[test]
    fn enter_presses_the_focused_button() {
        // Tab to Discard, then Enter or Space: discard (#58).
        let on = Some(Choice::Discard);
        assert_eq!(key_choice(Key::Enter, on), Some(Choice::Discard));
        assert_eq!(key_choice(Key::Space, on), Some(Choice::Discard));
        assert_eq!(key_choice(Key::Escape, on), Some(Choice::Cancel));
        // Nothing focused: Enter saves, Space does nothing.
        assert_eq!(key_choice(Key::Enter, None), Some(Choice::Save));
        assert_eq!(key_choice(Key::Space, None), None);
        assert_eq!(key_choice(Key::Escape, None), Some(Choice::Cancel));
        assert_eq!(key_choice(Key::A, on), None);
    }

    #[test]
    fn names() {
        assert_eq!(with_ext("a/b".into()), PathBuf::from("a/b.isoline"));
        assert_eq!(with_ext("a/b.isoline".into()), PathBuf::from("a/b.isoline"));
        assert_eq!(with_ext("a/b.txt".into()), PathBuf::from("a/b.txt"));
        assert_eq!(title("a.isoline", false, false), "isoline — a.isoline");
        assert_eq!(title("a.isoline", true, false), "isoline — a.isoline [+]");
        assert_eq!(
            title("a.isoline", true, true),
            "isoline — a.isoline [+] [deleted on disk]"
        );
        assert_eq!(
            dialog_dir(Some(Path::new("x/y.isoline"))),
            Some(PathBuf::from("x"))
        );
        assert_eq!(dialog_dir(Some(Path::new("y.isoline"))), None);
        assert_eq!(dialog_dir(None), None);
    }
}
