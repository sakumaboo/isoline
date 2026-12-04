//! The editor window: a File menu bar, a node canvas filling the left of
//! the window, a collapsible code pane under it, preview, params and
//! diagnostics as box-drawn panes on the right, and a status line
//! (docs/guides/editor.md). The pane borders can be dragged (#48).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{
    Color32, ColorImage, CornerRadius, CursorIcon, Event, Id, Key, Modifiers, Rect, Sense, Stroke,
    TextureHandle, TextureOptions, Ui, ViewportCommand, pos2, vec2,
};
use isoline_core::{Baked, Type};
use isoline_lang::Severity;
use isoline_lang::ast::StmtKind;
use isoline_lang::paths::{self, Mode};

use crate::bakeinfo;
use crate::canvas::{self, Canvas, Expand, NodeKey, Wire};
use crate::clip;
use crate::coderename::{self, CodeRename};
use crate::colorpick;
use crate::commands::{self, Command, PALETTE, PreviewBackend};
use crate::complete;
use crate::doc::{self, Document};
use crate::export;
use crate::files::{self, Choice, Op};
use crate::graph;
use crate::help;
use crate::highlight::{Class, classify_at};
use crate::history::{self, History, Snapshot};
use crate::instances;
use crate::keys::{self, HistoryKey, Normal, Replay, ToggleOff};
use crate::layout::{self, Border, Layout};
use crate::lines::{self, Clip};
use crate::nodecode::{self, Kind, NODE_CODE_ID, Region};
use crate::preview::{self, Done, Job, Outcome, Preview};
use crate::profile::Profile;
use crate::quick;
use crate::reload::{self, Seen, Watch};
use crate::theme::{self, ACCENT, BG, BORDER, DIM, ERROR, OK, TEXT, WARNING};
use crate::{args, palette, placement, ports, refactor, thumbs, widgets};

mod agent;

const DEBOUNCE: Duration = Duration::from_millis(120);
const CODE_ID: &str = "isoline-code";
/// The code pane's F2 rename field (#172).
const CODE_RENAME_ID: &str = "isoline-code-rename";
/// The Export dialog's content width, its label column and the room its
/// folder field leaves for the Browse… button (#156).
const EXPORT_W: f32 = 760.0;
/// The command palette's width, on a window wide enough for it (#193).
const PALETTE_W: f32 = 520.0;
/// The palette's command column, in characters: the marker, `:` and the
/// longest command.
const PALETTE_KEY_COLS: f32 = 16.0;
const EXPORT_LABEL_W: f32 = 64.0;
const EXPORT_BROWSE_W: f32 = 84.0;
/// The File menu's width: room for the longest entry, a gap and its
/// right-aligned shortcut.
const MENU_W: f32 = 300.0;
/// What the preview, and the session's `state`, say for a graph with no
/// `out` (#141).
pub const NO_OUTPUTS: &str = "no outputs: add `out NAME = …`";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Channel {
    Rgb,
    R,
    G,
    B,
    A,
}

impl Channel {
    fn next(self) -> Channel {
        match self {
            Channel::Rgb => Channel::R,
            Channel::R => Channel::G,
            Channel::G => Channel::B,
            Channel::B => Channel::A,
            Channel::A => Channel::Rgb,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Channel::Rgb => "rgb",
            Channel::R => "r",
            Channel::G => "g",
            Channel::B => "b",
            Channel::A => "a",
        }
    }
}

enum Overlay {
    None,
    Command(String),
    Palette { query: String, selected: usize },
    Help,
}

/// The code editor open on a node (#15); see [`nodecode`].
struct NodeEdit {
    kind: Kind,
    /// The part of the file it shows.
    region: Region,
    /// The node it hangs from. Its name follows a rename.
    key: NodeKey,
    /// The text `region` was last known in.
    seen: String,
    /// Opened this frame: place the cursor.
    fresh: bool,
    /// Frames, with no pointer button down, during which the editor keeps
    /// taking the keyboard: the click that opened it (a double-click, a
    /// menu entry) ends in the same frame and would otherwise take the
    /// keyboard away again as a click outside the editor.
    settle: u8,
    /// Put the editor's cursor at the app's cursor (on open, undo, redo).
    sync_cursor: bool,
    /// On open, select these file bytes instead (a quick expression's
    /// placeholder, #87).
    select: Option<(usize, usize)>,
    /// The selection last mirrored to the code pane (file bytes).
    mirrored: Option<(usize, usize)>,
    /// The node's box on screen when last drawn.
    anchor: Rect,
    /// Back in NORMAL with Ctrl+` (#44): the panel stays open but leaves
    /// the keyboard to NORMAL until `i` (or Ctrl+`) resumes it.
    paused: bool,
}

/// A params-pane value being typed into after a click (#86): component
/// `comp` of param `param`, checked like a node's value widget.
struct ParamTyping {
    param: usize,
    comp: usize,
    buf: String,
    like: widgets::Lit,
    /// Focus the field, its text selected, on the next frame.
    fresh: bool,
}

/// The file changed on disk where the buffer has unsaved edits too (#103).
struct DiskConflict {
    /// The disk's text.
    theirs: String,
    /// How many places both changed.
    places: usize,
    /// "show diff": buffer against disk, while shown.
    diff: Option<Vec<reload::Line>>,
}

/// Save found newer text on disk (#103): overwrite, merge or cancel.
struct SaveWarn {
    /// The save's target (`None`: the open file).
    path: Option<PathBuf>,
    theirs: String,
}

struct LastBake {
    baked: Baked,
    backend: PreviewBackend,
    timing: preview::Timing,
    generation: u64,
}

/// The status line's pass counts after the bake time: ` · 2 passes, 3
/// cached` (empty for a graph without passes).
fn pass_counts(c: crate::passcache::PassCounts) -> String {
    let n = |k: usize, one: &str, many: &str| format!("{k} {}", if k == 1 { one } else { many });
    match (c.run, c.reused) {
        (0, 0) => String::new(),
        (r, 0) => format!(" · {}", n(r, "pass", "passes")),
        (0, k) => format!(" · {} cached", n(k, "pass", "passes")),
        (r, k) => format!(" · {}, {k} cached", n(r, "pass", "passes")),
    }
}

pub struct App {
    doc: Document,
    preview: Preview,
    texture: Option<TextureHandle>,
    last: Option<LastBake>,
    texture_dirty: bool,
    /// Bake error from the worker (shown in diagnostics).
    bake_error: Option<String>,
    /// The running preview bake's progress through its passes (#79).
    bake_progress: Option<preview::Progress>,
    /// The newest edit waits for its GPU pipelines to compile (#138): the
    /// preview keeps the last image and says "compiling… n s".
    compiling: Option<preview::CompileWait>,
    /// The GPU device of the last GPU bake, as it was after it (#125).
    gpu_device: Option<preview::Device>,
    /// The slow-bake rule's count, and its run while the hint shows (#125).
    slow: bakeinfo::SlowBakes,
    slow_run: Option<u32>,
    /// One past the newest generation `:cancel` stopped (0: none yet).
    cancel_asked: u64,
    /// Text changed at this instant; recompile once it is `DEBOUNCE` old.
    pending: Option<Instant>,
    submitted: u64,
    /// The generation of the last preview bake that ended, however it
    /// ended (baked, failed, cancelled); `None` before the first (#139).
    finished: Option<u64>,
    overlay: Overlay,
    insert: bool,
    output: usize,
    tile: u32,
    channel: Channel,
    param: usize,
    /// The selected component of a vector param (its slider row).
    param_comp: usize,
    backend: PreviewBackend,
    /// The canvas graph; the last good one while the text has a parse error.
    graph: graph::Graph,
    cursor: usize,
    /// Move the code cursor here (char index) on the next frame.
    jump: Option<usize>,
    pending_g: bool,
    message: Option<(String, Color32)>,
    bake_job: Option<Receiver<(u8, Vec<String>)>>,
    /// The last bake's, export's or GPU reset's lines in the diagnostics
    /// pane, and the buffer generation they were made at: the next edit
    /// clears them (#141), so they never outlive the text they were about.
    log: Vec<String>,
    log_generation: u64,
    allow_close: bool,
    /// Slider ranges for params without a declared range, fixed when first
    /// seen so the slider does not drift as the value changes.
    ranges: std::collections::HashMap<String, (f64, f64)>,
    /// Params and outputs of the last error-free compile, shown (read-only)
    /// while a parse error hides the current ones.
    good_params: Vec<isoline_lang::ParamInfo>,
    good_outputs: Vec<(String, Type)>,
    /// The node canvas: view, session positions, `#[pos]` pins, selection.
    canvas: Canvas,
    /// Whether the code pane is shown under the canvas.
    code_open: bool,
    /// Undo / redo for every edit: params, wiring, fmt, canvas and typing.
    history: History,
    /// The param slider whose press-drag-release gesture is one undo step.
    slider_run: Option<(usize, usize)>,
    /// Node thumbnails on `#[preview]` blocks (#14).
    thumbs: thumbs::Thumbs,
    /// Literals replaced by a wire this session, by `(block, input)`, so
    /// disconnecting the wire puts them back (`soft: float = 0.004`).
    replaced: std::collections::HashMap<(String, String), String>,
    /// Input typed in the same frame as a mode change, replayed next frame
    /// so it is handled in order (#27, see [`keys`]).
    replay: Vec<Event>,
    /// The literal widget gesture that is one undo step (#12).
    literal_run: widgets::Run,
    /// The colour picker open on a code swatch: its text field, the byte
    /// offset of its literal there, and
    /// whether it opened this frame (#50).
    code_picker: Option<(SwatchHost, usize, bool)>,
    /// The colour picker open on a colour param: its index, and whether it
    /// opened this frame (#50).
    param_picker: Option<(usize, bool)>,
    /// A params-pane value being typed into (#86).
    param_typing: Option<ParamTyping>,
    /// The code pane's F2 rename field while it is open (#172).
    code_rename: Option<CodeRename>,
    /// The code editor open on a node (#15).
    node_edit: Option<NodeEdit>,
    /// Give the code pane this selection on the next frame, as file bytes
    /// `(primary, secondary)`, without taking the keyboard: it mirrors the
    /// node editor's.
    mirror: Option<(usize, usize)>,
    /// The text the code pane's selection was last placed in, when a value
    /// widget has rewritten the buffer since: the pane carries its selection
    /// through the edit on the next frame ([`history::map_cursor`], #171).
    remap: Option<String>,
    /// The pane sizes, saved across runs (#48).
    layout: Layout,
    /// A File op run at the end of the frame (menu or shortcut).
    file_op: Option<Op>,
    /// The op waiting on "save changes?" (#48).
    confirm: Option<Op>,
    /// Enter, Space or Esc pressed while `confirm` is up.
    confirm_key: Option<Choice>,
    /// The confirm dialog's buttons as last drawn, so Enter and Space go to
    /// the one with keyboard focus (#58).
    confirm_ids: Vec<(Id, Choice)>,
    /// A widget other than a text field had the keyboard this frame (a
    /// button focused with Tab): NORMAL leaves Enter and Space to it (#58).
    button_focus: bool,
    /// How a vim key (`a A I o O`) entered INSERT, applied by the field
    /// that takes the keyboard (#44).
    enter: Option<lines::Enter>,
    /// The text of the last whole-line copy or cut (#44): pasting exactly
    /// that text puts it above the cursor's line.
    line_clip: Option<String>,
    /// Text a canvas copy or cut puts on the clipboard this frame (#105).
    clipboard_out: Option<String>,
    /// The completion popup of the field INSERT types into (#57).
    complete: complete::Popup,
    /// Frame timing behind `ISOLINE_PROFILE=1` (#41).
    profile: Profile,
    /// The File → Export… dialog while it is up (#64).
    export: Option<export::Dialog>,
    /// The running export: its result, when it started, what it does.
    export_job: Option<(Receiver<export::Outcome>, Instant, String)>,
    /// The dialog's last settings for each graph this session.
    export_memory: std::collections::HashMap<Option<PathBuf>, export::Settings>,
    /// The folder of the last good export and its status message: "open
    /// folder" shows while that message does.
    exported: Option<(PathBuf, String)>,
    /// Run the export, or the dialog's folder picker, at the end of the
    /// frame (a native dialog blocks).
    export_go: bool,
    export_browse: bool,
    /// The open file on disk, polled for other programs' writes (#103).
    disk: Watch,
    /// Overlapping changes on disk and in the buffer, asking what to keep.
    disk_conflict: Option<DiskConflict>,
    /// A save that found newer text on disk, asking first.
    save_warn: Option<SaveWarn>,
    /// The live session for external programs (#104).
    agent: crate::session::Agent,
    /// External programs' toasts (`NAME: text`) and when each came.
    toasts: Vec<(String, Instant)>,
    /// The canvas pane, each node's box on screen and what the pointer is
    /// on, as last drawn (for `session state` and marks).
    canvas_rect: Rect,
    screen: Vec<Rect>,
    hover: Option<canvas::Hit>,
    egui_ctx: egui::Context,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> App {
        theme::apply(&cc.egui_ctx);
        let size = export::preview_size_for(path.as_deref(), (512, 512));
        let (doc, message) = match path {
            Some(p) => match Document::open(&p, size) {
                Ok(d) => (d, None),
                Err(e) => (
                    Document::untitled(size),
                    Some((format!("{}: {e}", p.display()), ERROR)),
                ),
            },
            None => (Document::untitled(size), None),
        };
        let ctx = cc.egui_ctx.clone();
        let preview = Preview::spawn(move || ctx.request_repaint());
        let disk = Watch::new(doc.path.as_deref(), doc.saved_text());
        let mut app = App {
            disk,
            disk_conflict: None,
            save_warn: None,
            graph: graph::build(&doc.text, &doc.compiled),
            doc,
            preview,
            texture: None,
            last: None,
            texture_dirty: false,
            bake_error: None,
            bake_progress: None,
            compiling: None,
            gpu_device: None,
            slow: bakeinfo::SlowBakes::default(),
            slow_run: None,
            cancel_asked: 0,
            pending: None,
            submitted: u64::MAX,
            finished: None,
            overlay: Overlay::None,
            insert: false,
            output: 0,
            tile: 1,
            channel: Channel::Rgb,
            param: 0,
            param_comp: 0,
            backend: PreviewBackend::Auto,
            cursor: 0,
            jump: None,
            pending_g: false,
            message: message.or(Some((
                ":help for keys · i to edit · Ctrl+P for commands".into(),
                DIM,
            ))),
            bake_job: None,
            log: Vec::new(),
            log_generation: 0,
            allow_close: false,
            ranges: std::collections::HashMap::new(),
            good_params: Vec::new(),
            good_outputs: Vec::new(),
            canvas: Canvas::default(),
            code_open: false,
            history: History::default(),
            slider_run: None,
            thumbs: thumbs::Thumbs::default(),
            replaced: std::collections::HashMap::new(),
            replay: Vec::new(),
            literal_run: widgets::Run::default(),
            code_picker: None,
            param_picker: None,
            param_typing: None,
            code_rename: None,
            node_edit: None,
            mirror: None,
            remap: None,
            layout: cc
                .storage
                .and_then(|s| s.get_string(layout::STORAGE_KEY))
                .map(|s| Layout::decode(&s))
                .unwrap_or_default(),
            file_op: None,
            confirm: None,
            confirm_key: None,
            confirm_ids: Vec::new(),
            button_focus: false,
            enter: None,
            line_clip: None,
            clipboard_out: None,
            complete: complete::Popup::default(),
            profile: Profile::from_env(),
            export: None,
            export_job: None,
            export_memory: std::collections::HashMap::new(),
            exported: None,
            export_go: false,
            export_browse: false,
            agent: crate::session::Agent::default(),
            toasts: Vec::new(),
            canvas_rect: Rect::NOTHING,
            screen: Vec::new(),
            hover: None,
            egui_ctx: cc.egui_ctx.clone(),
        };
        app.start_agent(cc.storage);
        if cc
            .storage
            .and_then(|s| s.get_string(thumbs::STORAGE_KEY))
            .is_some_and(|s| thumbs::decode(&s))
        {
            app.thumbs.set_hidden(true);
            app.doc.thumbs_hidden = true;
            app.doc.changed();
        }
        app.remember_good();
        if app.graph.stale {
            app.note_stale();
        }
        app.canvas.sync(&app.doc.text, &app.doc.compiled);
        app.thumbs.sync(
            graph::parses(&app.doc.text, &app.doc.compiled),
            &app.doc.compiled,
        );
        app.submit();
        app
    }

    // ---- compile / preview ------------------------------------------------

    /// Recompile now if an edit is waiting on the debounce.
    fn flush(&mut self) {
        if self.pending.take().is_some() {
            self.doc.changed();
            self.after_compile();
        }
    }

    fn remember_good(&mut self) {
        if !self.doc.compiled.has_errors() {
            self.good_params = self.doc.compiled.params.clone();
            self.good_outputs = self.doc.compiled.outputs.clone();
        }
    }

    /// Say in the status line that the parser could not recover (#49).
    fn note_stale(&mut self) {
        self.message = Some((
            "parse error: can't recover the statements around it · the graph shows the last good version"
                .into(),
            WARNING,
        ));
    }

    fn after_compile(&mut self) {
        self.remember_good();
        let was_stale = self.graph.stale;
        self.graph.sync(&self.doc.text, &self.doc.compiled);
        self.graph.set_transients(self.canvas.transients());
        if self.graph.stale && !was_stale {
            self.note_stale();
        }
        self.canvas.sync(&self.doc.text, &self.doc.compiled);
        // Thumbnails keep their last bake until the file compiles again; a
        // recovered parse error has no block types to bake from (#49).
        self.thumbs.sync(
            graph::parses(&self.doc.text, &self.doc.compiled),
            &self.doc.compiled,
        );
        self.track_node_edit(true);
        let n = self.doc.compiled.params.len();
        self.param = self.param.min(n.saturating_sub(1));
        self.param_comp = self
            .param_comp
            .min(self.param_comps(self.param).saturating_sub(1));
        self.submit();
    }

    fn submit(&mut self) {
        if self.submitted == self.doc.generation {
            return;
        }
        if let (Some(p), Some(g)) = (&self.doc.compiled.staged, &self.doc.compiled.gpu_staged) {
            self.submitted = self.doc.generation;
            self.preview.submit(Job {
                generation: self.doc.generation,
                program: Arc::new(p.clone()),
                gpu_program: Arc::new(g.clone()),
                size: self.doc.size,
                backend: self.backend,
                thumbs: self.doc.thumbs.clone().map(Arc::new),
            });
        }
    }

    /// Stop the running preview bake at its next pass (`:cancel`, the
    /// status line's ✕): the preview keeps its last image until the next
    /// edit (#79).
    fn cancel_bake(&mut self) {
        let Some(p) = &self.bake_progress else {
            self.message = Some(("no preview bake is running".into(), DIM));
            return;
        };
        self.cancel_asked = self.cancel_asked.max(p.generation + 1);
        self.preview.cancel(p.generation);
    }

    /// Drop the preview's GPU device, its pipeline cache and the GPU pass
    /// cache, and re-bake on a new device (`:gpu-reset`, the palette,
    /// `isoline session gpu-reset`; #125).
    fn reset_gpu(&mut self) {
        self.preview.reset_gpu();
        self.slow.clear();
        self.slow_run = None;
        self.message = Some((
            "resetting the GPU: the next bake opens a new device".into(),
            WARNING,
        ));
        self.force_rebake();
    }

    fn force_rebake(&mut self) {
        self.submitted = u64::MAX;
        self.submit();
    }

    fn receive(&mut self) {
        // Thumbnail bake errors are rare (the main bake reports them); keep
        // the last good thumbnails.
        if let Some(t) = self.preview.poll_thumbs()
            && let Ok(baked) = t.baked
        {
            self.thumbs.receive(baked, t.elapsed);
        }
        if let Some(p) = self.preview.poll_progress()
            && self
                .last
                .as_ref()
                .is_none_or(|l| l.generation < p.generation)
        {
            self.bake_progress = Some(p);
        }
        if let Some(c) = self.preview.poll_compile() {
            self.compiling = c;
        }
        if let Some(done) = self.preview.poll() {
            if self
                .compiling
                .is_some_and(|c| c.generation <= done.generation)
            {
                self.compiling = None;
            }
            if self.profile.on() {
                eprintln!("{}", bakeinfo::profile_line(&done));
            }
            let Done {
                generation,
                outcome,
                backend,
                timing,
                note,
                device,
            } = done;
            self.finished = Some(generation);
            if let Some(n) = note {
                let reset = n.starts_with("GPU reset");
                self.add_log(vec![n.clone()]);
                self.message = Some((n, if reset { WARNING } else { DIM }));
                if reset {
                    self.slow.clear();
                }
            }
            if let Some(d) = device {
                if d.health.is_lost() {
                    self.message = Some((
                        format!(
                            "{} · the next bake opens a new device (:gpu-reset now)",
                            d.health
                        ),
                        ERROR,
                    ));
                }
                self.gpu_device = Some(d);
            }
            if self
                .bake_progress
                .as_ref()
                .is_some_and(|p| p.generation <= generation)
            {
                self.bake_progress = None;
            }
            if !matches!(outcome, Outcome::Cancelled) {
                let run = if matches!(outcome, Outcome::Failed(_)) {
                    self.slow.clear();
                    None
                } else {
                    // The whole bake counts, compiles too (#141); the hint
                    // says which part was slow.
                    self.slow.record(backend, timing.elapsed)
                };
                if let Some(n) = run {
                    self.message = Some((bakeinfo::slow_hint(n, &timing), WARNING));
                } else if self.slow_run.is_some()
                    && self
                        .message
                        .as_ref()
                        .is_some_and(|(m, _)| m.starts_with("bakes are slow"))
                {
                    self.message = None;
                }
                self.slow_run = run;
            }
            match outcome {
                Outcome::Baked(baked) => {
                    self.last = Some(LastBake {
                        baked,
                        backend,
                        timing,
                        generation,
                    });
                    self.bake_error = None;
                    self.texture_dirty = true;
                }
                Outcome::Failed(e) => self.bake_error = Some(e),
                // A newer job is on its way, or the user stopped this one
                // (:cancel); the last image stays.
                Outcome::Cancelled => {
                    if self.cancel_asked > generation {
                        self.message = Some((
                            "preview bake cancelled; showing the last image".into(),
                            WARNING,
                        ));
                    }
                }
            }
        }
        if let Some(rx) = &self.bake_job
            && let Ok((code, lines)) = rx.try_recv()
        {
            self.bake_job = None;
            let wrote = lines
                .iter()
                .filter(|l| l.trim_start().starts_with("wrote"))
                .count();
            self.message = Some(if code == 0 {
                (
                    format!("baked · {wrote} target(s) written (see diagnostics)"),
                    OK,
                )
            } else {
                (format!("bake failed (exit {code}); see diagnostics"), ERROR)
            });
            self.log.clear();
            self.add_log(lines);
        }
        self.receive_export();
    }

    /// Add lines to the diagnostics pane's log, after dropping what an
    /// older buffer left there.
    fn add_log(&mut self, lines: Vec<String>) {
        self.drop_stale_log();
        self.log.extend(lines);
        self.log_generation = self.doc.generation;
    }

    /// The log is about an older buffer: drop it (#141).
    fn drop_stale_log(&mut self) {
        if self.log_generation != self.doc.generation {
            self.log.clear();
        }
    }

    /// The graph compiles but has no `out` (#141): nothing to bake or
    /// show. With errors, the last good outputs stand in, so it is not this.
    fn no_outputs(&self) -> bool {
        !self.doc.compiled.has_errors() && self.doc.compiled.outputs.is_empty()
    }

    fn output_names(&self) -> Vec<(String, Type)> {
        if self.doc.compiled.outputs.is_empty() {
            self.good_outputs.clone()
        } else {
            self.doc.compiled.outputs.clone()
        }
    }

    fn update_texture(&mut self, ctx: &egui::Context) {
        if !self.texture_dirty {
            return;
        }
        let Some(last) = &self.last else { return };
        let names = self.output_names();
        let Some((name, _)) = names.get(self.output.min(names.len().saturating_sub(1))) else {
            return;
        };
        let Some(o) = last.baked.output(name).or(last.baked.outputs.first()) else {
            return;
        };
        let mut rgba = isoline_io::display_rgba8(&last.baked, o);
        for px in rgba.as_chunks_mut::<4>().0 {
            let v = match self.channel {
                Channel::Rgb => None,
                Channel::R => Some(px[0]),
                Channel::G => Some(px[1]),
                Channel::B => Some(px[2]),
                Channel::A => Some(px[3]),
            };
            if let Some(v) = v {
                px[..3].fill(v);
            }
            px[3] = 255;
        }
        let image = ColorImage::from_rgba_unmultiplied(
            [last.baked.width as usize, last.baked.height as usize],
            &rgba,
        );
        let options = TextureOptions {
            magnification: egui::TextureFilter::Nearest,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::Repeat,
            mipmap_mode: None,
        };
        match &mut self.texture {
            Some(t) => t.set(image, options),
            None => self.texture = Some(ctx.load_texture("preview", image, options)),
        }
        self.texture_dirty = false;
    }

    // ---- actions ----------------------------------------------------------

    fn set_output(&mut self, i: usize) {
        if i < self.output_names().len() && i != self.output {
            self.output = i;
            self.texture_dirty = true;
        }
    }

    fn range_of(&mut self, i: usize) -> (f64, f64) {
        let p = &self.doc.compiled.params[i];
        if p.range.is_some() {
            return doc::param_range(p);
        }
        let r = self
            .ranges
            .entry(p.name.clone())
            .or_insert_with(|| doc::param_range(p));
        // Grow (never shrink) to keep typed-in values reachable.
        for &v in &p.value {
            r.0 = r.0.min(v);
            r.1 = r.1.max(v);
        }
        *r
    }

    /// Slider rows of param `i`: one per component of a vector, one for a
    /// scalar, and one (the picker) for a colour.
    fn param_comps(&self, i: usize) -> usize {
        self.doc.compiled.params.get(i).map_or(1, |p| {
            if p.ty == Type::Color {
                1
            } else {
                p.value.len().max(1)
            }
        })
    }

    /// Every params-pane row as `(param, component)`.
    fn param_rows(&self) -> Vec<(usize, usize)> {
        (0..self.doc.compiled.params.len())
            .flat_map(|i| (0..self.param_comps(i)).map(move |k| (i, k)))
            .collect()
    }

    /// Select row `row` (clamped) of the params pane.
    fn select_param_row(&mut self, row: usize) {
        let rows = self.param_rows();
        if let Some(&(i, k)) = rows.get(row.min(rows.len().saturating_sub(1))) {
            self.param = i;
            self.param_comp = k;
        }
    }

    /// Move the selection `by` rows (components, then params).
    fn move_param_row(&mut self, by: isize) {
        let rows = self.param_rows();
        let at = rows
            .iter()
            .position(|&r| r == (self.param, self.param_comp))
            .unwrap_or(0);
        self.select_param_row(at.saturating_add_signed(by));
    }

    fn nudge_param(&mut self, steps: f64) {
        self.flush();
        if self.param >= self.doc.compiled.params.len() {
            return;
        }
        let (lo, hi) = self.range_of(self.param);
        let p = &self.doc.compiled.params[self.param];
        let Some(&cur) = p.value.get(self.param_comp) else {
            return;
        };
        if p.ty == Type::Color {
            return;
        }
        let step = if p.ty == Type::Int {
            1.0
        } else {
            (hi - lo) / 100.0
        };
        let v = cur + step * steps;
        let label = format!("set {}", p.name);
        let before = self.snapshot();
        if self.doc.set_param_component(self.param, self.param_comp, v) {
            self.history.record(before, Some(label));
            self.after_compile();
        }
    }

    /// `gd`: select the definition of the name under the code cursor (a
    /// `fn`, param, `let` or block).
    fn goto_definition(&mut self) {
        match help::definition(&self.doc.compiled.file, &self.doc.text, self.cursor) {
            Some(s) => self.select_stmt(s),
            None => self.message = Some(("no definition under the cursor".into(), WARNING)),
        }
    }

    /// Whether F2 in NORMAL is the code pane's (#172): the pane is open, no
    /// node is selected on the canvas, and the code cursor is on a name. Else
    /// the canvas renames its selection, or the node under the code cursor.
    fn code_f2(&self) -> bool {
        self.code_open
            && self.node_edit.is_none()
            && self.canvas.selected().next().is_none()
            && refactor::symbol_at(&self.doc.compiled.file, &self.doc.text, self.cursor).is_some()
    }

    /// F2 in the code pane (#172): open the rename field on the name under
    /// the code cursor; `insert` says the pane was in INSERT.
    fn start_code_rename(&mut self, insert: bool) {
        self.flush();
        if self.graph.stale || !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error first".into(), WARNING));
            return;
        }
        self.complete.close();
        match coderename::start(&self.doc.text, &self.doc.compiled, self.cursor, insert) {
            Ok(r) => self.code_rename = Some(r),
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// The rename field closed (#172): Enter renames through the canvas's
    /// rename, as one undo step, and keeps the cursor on its occurrence; Esc
    /// (`to` is `None`) changes nothing. The pane goes back to the mode it
    /// was in.
    fn end_code_rename(&mut self, r: CodeRename, to: Option<String>) {
        let mut cursor = history::clamp_cursor(&self.doc.text, r.cursor);
        if let Some(to) = to.filter(|t| *t != r.name) {
            let same = self
                .doc
                .compiled
                .file
                .stmts
                .get(r.stmt)
                .map(|s| &s.name.name)
                == Some(&r.name);
            if !same {
                self.message = Some(("the file changed: press F2 again".into(), WARNING));
            } else {
                let old = self.doc.text.clone();
                let before = coderename::spans(&old, &self.doc.compiled, r.stmt);
                self.node_op(canvas::NodeOp::Rename { stmt: r.stmt, to });
                if self.doc.text != old {
                    cursor = coderename::cursor_after(
                        &before,
                        &self.doc.text,
                        &self.doc.compiled,
                        r.stmt,
                        r.cursor,
                    );
                }
            }
        }
        self.cursor = cursor;
        self.jump = Some(doc::byte_to_char(&self.doc.text, cursor));
        self.insert = r.insert;
    }

    /// Draw the F2 rename field over its name in the code pane (#172).
    fn code_rename_field(&mut self, ui: &mut Ui, out: &egui::text_edit::TextEditOutput) {
        let Some(r) = self.code_rename.as_mut() else {
            return;
        };
        let at = doc::byte_to_char(&self.doc.text, r.at.min(self.doc.text.len()));
        let pos = out.galley_pos + out.galley.pos_from_cursor(CCursor::new(at)).min.to_vec2();
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let cols = r.buf.chars().count().max(r.name.chars().count()) + 4;
        let margin = vec2(2.0, 0.0);
        let field = Rect::from_min_size(
            pos - margin,
            vec2(cols as f32 * theme::char_width(ui), row_h) + margin * 2.0,
        );
        let id = Id::unique(CODE_RENAME_ID);
        let resp = ui.put(
            field,
            egui::TextEdit::singleline(&mut r.buf)
                .id(id)
                .font(font)
                .margin(margin),
        );
        if std::mem::take(&mut r.fresh) {
            resp.request_focus();
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(0),
                CCursor::new(r.buf.chars().count()),
            )));
            state.store(ui.ctx(), id);
            return;
        }
        let to = match canvas::field_end(ui, &resp) {
            canvas::FieldEnd::Open => return,
            canvas::FieldEnd::Cancel => None,
            canvas::FieldEnd::Commit => Some(r.buf.trim().to_string()),
        };
        let r = self.code_rename.take().expect("open");
        self.end_code_rename(r, to);
    }

    /// "edit in code" on a read-only chip (#173): the code cursor goes to
    /// `expr` in statement `stmt`, or to the statement when it is not found.
    fn edit_in_code(&mut self, stmt: usize, expr: &str) {
        let Some(span) = self.doc.compiled.file.stmts.get(stmt).map(|s| s.span) else {
            return;
        };
        let found = self
            .doc
            .text
            .get(span.range())
            .and_then(|t| t.find(expr))
            .map(|off| span.start as usize + off);
        match found {
            Some(at) => {
                self.jump = Some(doc::byte_to_char(&self.doc.text, at));
                self.cursor = at;
            }
            None => self.select_stmt(stmt),
        }
    }

    fn select_stmt(&mut self, stmt: usize) {
        let file = &self.doc.compiled.file;
        if let Some(graph::Item::Error(e)) = graph::item(file, stmt) {
            let at = e.name.as_ref().map_or(e.span.start, |n| n.span.start) as usize;
            self.jump = Some(doc::byte_to_char(&self.doc.text, at));
            self.cursor = at;
            return;
        }
        if let Some(s) = self.doc.compiled.file.stmts.get(stmt) {
            let at = s.name.span.start as usize;
            self.jump = Some(doc::byte_to_char(&self.doc.text, at));
            self.cursor = at;
            if s.kind == StmtKind::Param
                && let Some(i) = self
                    .doc
                    .compiled
                    .params
                    .iter()
                    .position(|p| p.name == s.name.name)
            {
                self.param = i;
                self.param_comp = 0;
            }
            if s.kind == StmtKind::Out
                && let Some(i) = self
                    .doc
                    .compiled
                    .outputs
                    .iter()
                    .position(|(n, _)| *n == s.name.name)
            {
                self.set_output(i);
            }
        }
    }

    fn run_command(&mut self, ctx: &egui::Context, input: &str) {
        let cmd = match commands::parse(input) {
            Ok(c) => c,
            Err(e) if e.is_empty() => return,
            Err(e) => {
                self.message = Some((e, ERROR));
                return;
            }
        };
        self.message = None;
        match cmd {
            Command::Write(path) => self.write(path),
            Command::Edit { path, force } => {
                if self.doc.dirty() && !force {
                    self.message = Some(("unsaved changes (use :e! to discard)".into(), ERROR));
                    return;
                }
                self.open_path(&path);
            }
            Command::Quit { force } => {
                if self.doc.dirty() && !force {
                    self.message = Some((
                        "unsaved changes (use :q! to discard, :wq to save)".into(),
                        ERROR,
                    ));
                } else {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Command::WriteQuit => {
                self.write(None);
                if !self.doc.dirty() {
                    self.allow_close = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
            Command::Bake(size) => self.bake(size),
            Command::Export => self.open_export(ctx),
            Command::Size(s) => {
                let size = s.resolve(self.doc.size);
                self.doc.set_size(size);
                self.pending = None;
                self.after_compile();
                self.message = Some((
                    format!("preview {}", crate::commands::size_label(size)),
                    DIM,
                ));
            }
            Command::Backend(b) => {
                self.backend = b;
                self.force_rebake();
            }
            Command::Tile(n) => self.tile = n,
            Command::Fmt => {
                self.message = Some(match self.format() {
                    Ok(true) => ("formatted".into(), OK),
                    Ok(false) => ("already formatted".into(), DIM),
                    Err(e) => (e, ERROR),
                });
            }
            Command::Help => self.overlay = Overlay::Help,
            Command::Cancel => self.cancel_bake(),
            Command::GpuReset => self.reset_gpu(),
            Command::Paths(m) => self.paths_all(m),
            Command::Path(m) => self.code_path(m),
        }
    }

    // ---- path arguments (#99) ----------------------------------------------

    /// The saved graph's folder; `None` for an unsaved graph.
    fn graph_dir(&self) -> Option<String> {
        self.doc.path.as_deref().and_then(paths::graph_dir)
    }

    /// Where the graph's relative paths start: its folder, or the current
    /// directory for an unsaved graph.
    fn path_base(&self) -> Option<String> {
        self.graph_dir().or_else(paths::current_dir)
    }

    /// The folder the file dialog opens in for `cur`: the current file's,
    /// else the graph's.
    fn pick_dir(&self, cur: Option<&str>) -> Option<PathBuf> {
        let base = self.path_base();
        cur.zip(base.as_deref())
            .map(|(c, b)| PathBuf::from(paths::absolute(c, b)))
            .and_then(|f| f.parent().map(Path::to_path_buf))
            .filter(|d| d.is_dir())
            .or_else(|| self.graph_dir().map(PathBuf::from))
    }

    /// `chosen` as the graph writes it: relative to a saved graph's folder
    /// (absolute on another volume), absolute for an unsaved graph.
    fn written(&self, chosen: &Path) -> String {
        paths::written(&chosen.to_string_lossy(), self.graph_dir().as_deref())
    }

    /// The `…` of a path row: the file dialog, then the row's path.
    fn pick_path(&mut self, node: usize, input: usize) {
        let Some(p) = self.graph.nodes.get(node).and_then(|n| n.inputs.get(input)) else {
            return;
        };
        let exts = p.path.unwrap_or(&[]);
        let dir = self.pick_dir(p.path_value().as_deref());
        if let Some(f) = files::pick_file(dir.as_deref(), exts) {
            self.set_path(node, input, &f);
        }
    }

    /// Set a path row to the file `f`: one undo step.
    fn set_path(&mut self, node: usize, input: usize, f: &Path) {
        let text = paths::literal(&self.written(f));
        self.set_literal(canvas::LitChange { node, input, text }, false);
    }

    /// A path row written relative or absolute (its menu).
    fn convert_path(&mut self, node: usize, input: usize, mode: Mode) {
        let Some(cur) = self
            .graph
            .nodes
            .get(node)
            .and_then(|n| n.inputs.get(input))
            .and_then(graph::Port::path_value)
        else {
            return;
        };
        match self.convert_one(&cur, mode) {
            Ok(new) => {
                let text = paths::literal(&new);
                self.set_literal(canvas::LitChange { node, input, text }, false);
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// `cur` written the `mode` way, or why not.
    fn convert_one(&self, cur: &str, mode: Mode) -> Result<String, String> {
        let base = match (mode, self.graph_dir()) {
            (Mode::Relative, None) => {
                return Err("save the graph first: relative paths start at its folder".into());
            }
            (_, Some(d)) => d,
            (Mode::Absolute, None) => self.path_base().ok_or("no current folder")?,
        };
        paths::convert(cur, mode, &base).ok_or_else(|| match mode {
            Mode::Relative if paths::is_absolute(cur) => {
                format!("{cur} is on another volume: it can only be absolute")
            }
            m => format!("{cur} is already {}", m.name()),
        })
    }

    /// Every path argument written the `mode` way (File menu, `:paths`):
    /// one undo step.
    fn paths_all(&mut self, mode: Mode) {
        self.flush();
        let base = match (mode, self.graph_dir()) {
            (Mode::Relative, None) => {
                self.message = Some((
                    "save the graph first: relative paths start at its folder".into(),
                    WARNING,
                ));
                return;
            }
            (_, Some(d)) => d,
            (Mode::Absolute, None) => match self.path_base() {
                Some(d) => d,
                None => return,
            },
        };
        let (new, n) = paths::convert_all(&self.doc.text, mode, &base);
        if n == 0 {
            self.message = Some((format!("no paths to make {}", mode.name()), DIM));
            return;
        }
        let label = format!(
            "made {n} path{} {}",
            if n == 1 { "" } else { "s" },
            mode.name()
        );
        self.replace_text_labeled(new, Some(label.clone()));
        self.message = Some((format!("{label} · u to undo"), OK));
    }

    /// The path string under the code cursor (`:path`, Ctrl+Shift+O):
    /// browse for its file, or write it relative or absolute.
    fn code_path(&mut self, mode: Option<Mode>) {
        self.flush();
        let Some(arg) = crate::pathops::path_at(&self.doc.compiled.file, self.cursor) else {
            self.message = Some(("put the cursor in a path string".into(), WARNING));
            return;
        };
        let new = match mode {
            None => {
                let dir = self.pick_dir(Some(&arg.text));
                match files::pick_file(dir.as_deref(), arg.exts) {
                    Some(f) => self.written(&f),
                    None => return,
                }
            }
            Some(m) => match self.convert_one(&arg.text, m) {
                Ok(t) => t,
                Err(e) => {
                    self.message = Some((e, WARNING));
                    return;
                }
            },
        };
        match crate::pathops::replace_arg(&self.doc.text, &arg, &new) {
            Some(t) => {
                let label = format!("set path {new}");
                self.replace_text_labeled(t, Some(label.clone()));
                self.message = Some((format!("{label} · u to undo"), OK));
            }
            None => {
                self.message = Some(("the path string moved; try again".into(), WARNING));
            }
        }
    }

    /// Files dropped on the canvas: onto a path row, its new file; else one
    /// `image` node per image file where they fell, one undo step.
    fn drop_files(&mut self, d: canvas::DropFiles) {
        if let Some((node, input)) = d.onto {
            let exts = self.graph.nodes[node].inputs[input].path.unwrap_or(&[]);
            match d.files.iter().find(|f| crate::pathops::has_ext(f, exts)) {
                Some(f) => self.set_path(node, input, f),
                None => {
                    self.message = Some((format!("not a {} file", exts.join(" or ")), WARNING));
                }
            }
            return;
        }
        let exts = isoline_lang::builtins::IMAGE_EXTS;
        let (clip, skipped) = crate::pathops::image_clip(
            &self.doc.compiled.file,
            &d.files,
            exts,
            self.graph_dir().as_deref(),
        );
        let skip = match skipped.len() {
            0 => String::new(),
            _ => format!(" · skipped {} (not png or exr)", skipped.join(", ")),
        };
        if clip.is_empty() {
            self.message = Some((format!("nothing to add{skip}"), WARNING));
            return;
        }
        let at = (placement::snap(d.at.0), placement::snap(d.at.1));
        self.node_op(canvas::NodeOp::Paste { text: clip, at });
        if let Some((m, OK)) = &self.message
            && let Some(rest) = m.strip_prefix("pasted ")
        {
            self.message = Some((format!("added {rest}{skip}"), OK));
        }
    }

    /// Format the buffer, keeping the cursor on the same line and column.
    fn format(&mut self) -> Result<bool, String> {
        self.flush();
        let (line, col) = doc::line_col(&self.doc.text, self.cursor);
        let before = self.snapshot();
        let changed = self.doc.format()?;
        if changed {
            self.history.record(before, Some("fmt".into()));
            let text = &self.doc.text;
            let line_start: usize = text
                .split_inclusive('\n')
                .take(line - 1)
                .map(str::len)
                .sum();
            let line_text = text[line_start.min(text.len())..]
                .split('\n')
                .next()
                .unwrap_or("");
            let col_byte = line_text
                .char_indices()
                .nth(col - 1)
                .map_or(line_text.len(), |(b, _)| b);
            self.cursor = (line_start + col_byte).min(text.len());
            self.jump = Some(doc::byte_to_char(text, self.cursor));
            self.after_compile();
        }
        Ok(changed)
    }

    /// Replace the buffer with `doc` (a new or opened file).
    fn load(&mut self, doc: Document) {
        self.doc = doc;
        self.code_rename = None;
        self.agent.set_file(self.doc.path.as_deref());
        self.disk = Watch::new(self.doc.path.as_deref(), self.doc.saved_text());
        self.disk_conflict = None;
        self.save_warn = None;
        self.ranges.clear();
        self.output = 0;
        self.param = 0;
        self.param_comp = 0;
        self.last = None;
        self.texture = None;
        self.submitted = u64::MAX;
        self.canvas.reset();
        // Nothing to keep from another file, even on a parse error.
        self.graph = graph::build(&self.doc.text, &self.doc.compiled);
        self.history.clear();
        self.replaced.clear();
        self.node_edit = None;
        self.cursor = 0;
        self.jump = Some(0);
        self.after_compile();
        if self.graph.stale {
            self.note_stale();
        }
    }

    fn open_path(&mut self, path: &std::path::Path) {
        match Document::open(path, export::preview_size_for(Some(path), self.doc.size)) {
            Ok(d) => {
                self.load(d);
                self.message = Some((format!("opened {}", path.display()), DIM));
            }
            Err(e) => self.message = Some((format!("{}: {e}", path.display()), ERROR)),
        }
    }

    // ---- File menu (#48) --------------------------------------------------

    /// Run a File op; New, Open and Exit on a dirty buffer ask first.
    fn file(&mut self, ctx: &egui::Context, op: Op) {
        if op.asks_first() && self.doc.dirty() {
            self.ask(ctx, op);
            return;
        }
        self.file_now(ctx, op);
    }

    /// Put up "save changes?" for `op`. A text field holding the keyboard
    /// lets it go, so Tab reaches the dialog's buttons (#58).
    fn ask(&mut self, ctx: &egui::Context, op: Op) {
        self.confirm = Some(op);
        self.confirm_key = None;
        self.insert = false;
        self.history.end_typing();
        ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
    }

    /// Run a File op without asking.
    fn file_now(&mut self, ctx: &egui::Context, op: Op) {
        match op {
            Op::New => {
                self.load(Document::untitled(self.doc.size));
                self.message = Some(("new graph".into(), DIM));
            }
            Op::Open => {
                if let Some(p) = files::pick_open(self.doc.path.as_deref()) {
                    self.open_path(&p);
                }
            }
            Op::Save => {
                self.save_file();
            }
            Op::SaveAs => {
                self.save_as();
            }
            Op::Export => self.open_export(ctx),
            Op::Exit => {
                self.allow_close = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// Save to the file, or ask for a name if there is none. Whether the
    /// buffer is saved now.
    fn save_file(&mut self) -> bool {
        if self.doc.path.is_none() {
            return self.save_as();
        }
        self.write(None);
        !self.doc.dirty()
    }

    /// Save under a name from the native dialog. Whether the buffer is
    /// saved now (not when the dialog is cancelled).
    fn save_as(&mut self) -> bool {
        match files::pick_save(self.doc.path.as_deref(), &self.doc.name()) {
            Some(p) => {
                self.write(Some(p));
                !self.doc.dirty()
            }
            None => false,
        }
    }

    /// The answer to "save changes?" for `op`.
    fn choose(&mut self, ctx: &egui::Context, op: Op, choice: Choice) {
        self.confirm = None;
        self.confirm_key = None;
        match choice {
            Choice::Save => {
                if self.save_file() {
                    self.file_now(ctx, op);
                }
            }
            Choice::Discard => self.file_now(ctx, op),
            Choice::Cancel => self.message = Some(("cancelled".into(), DIM)),
        }
    }

    /// Save (formatting first, as the design asks, when the buffer parses).
    /// Newer text on the target file than last loaded or saved asks first
    /// (#103).
    fn write(&mut self, path: Option<PathBuf>) {
        let target = path.clone().or_else(|| self.doc.path.clone());
        let same_file = path.is_none() || path == self.doc.path;
        if let Some(t) = &target
            && same_file
            && let Some(theirs) = self.disk.newer(t)
            && theirs != self.doc.text
        {
            self.save_warn = Some(SaveWarn { path, theirs });
            self.insert = false;
            self.history.end_typing();
            return;
        }
        self.write_now(path);
    }

    /// Save without looking at the disk first.
    fn write_now(&mut self, path: Option<PathBuf>) {
        self.write_by(path, "user");
    }

    /// [`Self::write_now`], the `saved` event from `actor` (`session save`
    /// gives the external program's name).
    pub(crate) fn write_by(&mut self, path: Option<PathBuf>, actor: &str) {
        let fmt_note = match self.format() {
            Ok(true) => " (formatted)",
            Ok(false) => "",
            Err(_) => " (not formatted: parse errors)",
        };
        // Save As into another folder (#99): relative paths are rebased, so
        // they name the same files; one undo step with the save.
        let mut rebased = String::new();
        if let Some(p) = &path
            && let (Some(old), Some(new)) = (self.path_base(), paths::graph_dir(p))
            && old != new
        {
            let (t, n) = paths::rebase_all(&self.doc.text, &old, &new);
            if n > 0 {
                let label = format!("rebased {n} path{}", if n == 1 { "" } else { "s" });
                rebased = format!(" ({label})");
                self.replace_text_labeled(t, Some(label));
            }
        }
        let r = match path {
            Some(p) => {
                let r = self.doc.save_as(p);
                // A new folder can change which images can be read: the
                // graph follows the recompile.
                self.after_compile();
                r
            }
            None => self.doc.save(),
        };
        self.message = Some(match r {
            Ok(p) => {
                // The editor's own write: no reload.
                self.disk.saw(&p, &self.doc.text);
                self.agent.events.push(
                    "saved",
                    Some(actor),
                    serde_json::json!({"file": p.to_string_lossy()}),
                );
                (format!("wrote {}{fmt_note}{rebased}", p.display()), OK)
            }
            Err(e) => (e.to_string(), ERROR),
        });
    }

    // ---- the open file changed on disk (#103) -----------------------------

    /// Look at the open file; act on another program's write or delete.
    fn watch_disk(&mut self, ctx: &egui::Context) {
        let Some(path) = self.doc.path.clone() else {
            return;
        };
        ctx.request_repaint_after(reload::POLL);
        if self.disk_conflict.is_some() || self.save_warn.is_some() {
            return;
        }
        match self.disk.poll(&path, Instant::now()) {
            Seen::Same => {}
            Seen::Changed(theirs) => self.disk_changed(theirs),
            Seen::Deleted => {
                self.message = Some((
                    format!(
                        "{} deleted on disk · the buffer is kept; saving recreates it",
                        self.doc.name()
                    ),
                    WARNING,
                ));
            }
            Seen::Back => {
                self.message = Some((format!("{} is back on disk", self.doc.name()), DIM));
            }
        }
    }

    /// The disk has `theirs`: reload a clean buffer, merge into a dirty
    /// one, or ask when both changed the same lines.
    fn disk_changed(&mut self, theirs: String) {
        self.flush();
        if theirs == self.doc.text {
            self.doc.set_saved(theirs);
            self.message = Some(("changed on disk to match the buffer".into(), DIM));
            return;
        }
        if !self.doc.dirty() {
            self.apply_external(theirs.clone());
            self.doc.set_saved(theirs);
            self.message = Some(("reloaded: changed on disk".into(), OK));
            return;
        }
        let m = reload::merge(self.doc.saved_text(), &self.doc.text, &theirs);
        if m.conflicts.is_empty() {
            self.apply_external(m.text);
            self.doc.set_saved(theirs);
            self.message = Some((
                "merged changes from disk into your unsaved edits (Ctrl+Z undoes)".into(),
                OK,
            ));
        } else {
            self.insert = false;
            self.history.end_typing();
            self.disk_conflict = Some(DiskConflict {
                theirs,
                places: m.conflicts.len(),
                diff: None,
            });
        }
    }

    /// Replace the buffer with text from disk as one "external edit" undo
    /// step, keeping the view, the selection, collapsed nodes, the node
    /// editor (by name) and the cursor (by line).
    fn apply_external(&mut self, text: String) {
        if text == self.doc.text {
            return;
        }
        let old = std::mem::take(&mut self.doc.text);
        let before = Snapshot {
            text: old.clone(),
            cursor: self.cursor,
        };
        self.history.record(before, Some(reload::LABEL.into()));
        self.agent.expect_reload(&text);
        self.agent
            .events
            .push("reloaded", None, serde_json::json!({}));
        self.cursor = reload::map_offset(&old, &text, self.cursor);
        self.jump = Some(doc::byte_to_char(&text, self.cursor));
        if let Some(ne) = &mut self.node_edit {
            ne.region.start = reload::map_offset(&old, &text, ne.region.start);
            ne.region.end = reload::map_offset(&old, &text, ne.region.end).max(ne.region.start);
            ne.seen = text.clone();
            ne.sync_cursor = true;
        }
        self.doc.text = text;
        self.slider_run = None;
        self.literal_run.end();
        self.param_typing = None;
        self.doc.changed();
        // The node editor follows its node by name where it still exists.
        if let Some(ne) = &mut self.node_edit
            && let Some((start, end)) = named_region(&self.doc.text, &self.doc.compiled, ne)
        {
            ne.region.start = start;
            ne.region.end = end;
        }
        self.after_compile();
    }

    /// "keep mine / take disk" in the conflict dialog.
    fn resolve_conflict(&mut self, take_disk: bool) {
        let Some(c) = self.disk_conflict.take() else {
            return;
        };
        if take_disk {
            self.apply_external(c.theirs.clone());
            self.doc.set_saved(c.theirs);
            self.message = Some(("took the disk's version (Ctrl+Z undoes)".into(), OK));
        } else {
            // The disk's text is the base now: saving overwrites it.
            self.doc.set_saved(c.theirs);
            self.message = Some((
                "kept your edits · saving overwrites the disk's version".into(),
                WARNING,
            ));
        }
    }

    /// The answer to "changed on disk" before a save.
    fn resolve_save_warn(&mut self, choice: SaveChoice) {
        let Some(w) = self.save_warn.take() else {
            return;
        };
        match choice {
            SaveChoice::Overwrite => self.write_now(w.path),
            SaveChoice::Merge => {
                self.disk.accept(&w.theirs);
                self.disk_changed(w.theirs);
            }
            SaveChoice::Cancel => self.message = Some(("not saved".into(), DIM)),
        }
    }

    /// The conflict dialog and the save warning (#103).
    fn disk_dialogs(&mut self, ctx: &egui::Context) {
        let frame = theme::dialog_frame().stroke(Stroke::new(1.0, WARNING));
        let name = self.doc.name();
        if let Some(c) = &mut self.disk_conflict {
            let mut pick = None;
            let esc = ctx.input(|i| i.key_pressed(Key::Escape));
            egui::Modal::new(Id::unique("isoline-disk-conflict"))
                .frame(frame)
                .show(ctx, |ui| {
                    // As wide as the hint, or the diff while it shows (#203).
                    let hint =
                        "keep mine: saving overwrites the disk · take disk: Ctrl+Z gets yours back";
                    let diff_cols = c.diff.as_ref().map_or(0.0, |d| {
                        d.iter()
                            .map(|l| match l {
                                reload::Line::Same(t)
                                | reload::Line::Ours(t)
                                | reload::Line::Theirs(t) => t.chars().count() as f32 + 3.0,
                                reload::Line::Skip(_) => 0.0,
                            })
                            .fold(0.0, f32::max)
                    });
                    theme::fit_dialog(
                        ui,
                        theme::PAD_DIALOG,
                        theme::line_cols(&[hint]).max(diff_cols),
                    );
                    ui.colored_label(WARNING, "changed on disk");
                    theme::rule(ui);
                    ui.colored_label(
                        TEXT,
                        format!(
                            "{name} changed on disk, and your unsaved edits change the same lines ({} place{}).",
                            c.places,
                            if c.places == 1 { "" } else { "s" }
                        ),
                    );
                    if let Some(d) = &c.diff {
                        ui.add_space(theme::GAP_M);
                        egui::ScrollArea::vertical()
                            .max_height(ctx.content_rect().height() * 0.5)
                            .max_width(ctx.content_rect().width() * 0.7)
                            .show(ui, |ui| {
                                for l in d {
                                    let (c, t) = match l {
                                        reload::Line::Same(t) => (DIM, format!("  {t}")),
                                        reload::Line::Ours(t) => (ACCENT, format!("- {t}")),
                                        reload::Line::Theirs(t) => (OK, format!("+ {t}")),
                                        reload::Line::Skip(n) => (BORDER, format!("  … {n} lines")),
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(t).monospace().color(c),
                                        )
                                        .extend(),
                                    );
                                }
                            });
                        ui.colored_label(DIM, "- yours (the buffer) · + the disk's");
                    }
                    ui.add_space(theme::GAP_M);
                    ui.colored_label(DIM, hint);
                    // No primary button: neither side is the safe default.
                    theme::footer(ui, |ui| {
                        if ui.button("take disk").clicked() {
                            pick = Some(true);
                        }
                        if ui.button("keep mine").clicked() {
                            pick = Some(false);
                        }
                        let label = if c.diff.is_some() { "hide diff" } else { "show diff" };
                        if ui.button(label).clicked() {
                            c.diff = match c.diff {
                                Some(_) => None,
                                None => Some(reload::diff(&self.doc.text, &c.theirs, 2)),
                            };
                        }
                    });
                });
            // No silent default: Esc only hides the diff.
            if esc && let Some(c) = &mut self.disk_conflict {
                c.diff = None;
            }
            if let Some(take) = pick {
                self.resolve_conflict(take);
            }
        }
        if self.save_warn.is_some() {
            let mut pick = None;
            let r = egui::Modal::new(Id::unique("isoline-save-warn"))
                .frame(frame)
                .show(ctx, |ui| {
                    let hint = "merge: take the disk's changes into the buffer first · Esc cancels";
                    theme::fit_dialog(ui, theme::PAD_DIALOG, theme::line_cols(&[hint]));
                    ui.colored_label(WARNING, "newer on disk");
                    theme::rule(ui);
                    ui.colored_label(
                        TEXT,
                        format!("{name} changed on disk since it was loaded or saved."),
                    );
                    ui.add_space(theme::GAP_M);
                    ui.colored_label(DIM, hint);
                    // Right to left: merge, the safe choice, is the primary.
                    theme::footer(ui, |ui| {
                        if ui.add(theme::primary("merge")).clicked() {
                            pick = Some(SaveChoice::Merge);
                        }
                        if ui.button("overwrite").clicked() {
                            pick = Some(SaveChoice::Overwrite);
                        }
                        if ui.button("cancel").clicked() {
                            pick = Some(SaveChoice::Cancel);
                        }
                    });
                });
            if r.should_close() && pick.is_none() {
                pick = Some(SaveChoice::Cancel);
            }
            if let Some(c) = pick {
                self.resolve_save_warn(c);
            }
        }
    }

    /// `:bake` (F5) runs `isoline build FILE` in-process, the CLI's code path,
    /// with the graph's own manifest (#141): the nearest `isoline.toml` from
    /// the graph's folder up, as Export finds it, not from the editor's
    /// working folder. A graph with a manifest target is baked as that
    /// target, file names and all.
    fn bake(&mut self, size: Option<(u32, u32)>) {
        let Some(path) = self.doc.path.clone() else {
            self.message = Some(("save the graph first (:w FILE)".into(), ERROR));
            return;
        };
        if self.doc.dirty() {
            self.message = Some((
                "unsaved changes; :w first (bake reads the file)".into(),
                ERROR,
            ));
            return;
        }
        if self.bake_job.is_some() {
            self.message = Some(("a bake is already running".into(), WARNING));
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        self.bake_job = Some(rx);
        self.message = Some((format!("baking {} …", self.doc.name()), ACCENT));
        std::thread::spawn(move || {
            let _ = tx.send(export::bake(&path, size));
        });
    }

    // ---- input ------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Input left over from the last frame's mode change goes first.
        let replayed = !self.replay.is_empty();
        if replayed {
            let mut replay = std::mem::take(&mut self.replay);
            ctx.input_mut(|i| {
                replay.append(&mut i.events);
                i.events = replay;
            });
        }
        // "Save changes?" takes the keyboard while it is up.
        if self.confirm.is_some() {
            // Enter and Space go to the button Tab focused; with none,
            // Enter saves (#58).
            let focused = ctx.memory(|m| m.focused());
            let on = self
                .confirm_ids
                .iter()
                .find(|(id, _)| Some(*id) == focused)
                .map(|&(_, c)| c);
            let pressed = ctx.input_mut(|i| {
                let keys = [Key::Escape, Key::Enter, Key::Space]
                    .into_iter()
                    .filter(|k| i.consume_key(Modifiers::NONE, *k))
                    .collect::<Vec<_>>();
                i.events
                    .retain(|e| !matches!(e, Event::Key { .. } | Event::Text(_)));
                keys
            });
            if let Some(c) = pressed.into_iter().find_map(|k| files::key_choice(k, on)) {
                self.confirm_key = Some(c);
            }
            return;
        }
        // The Export dialog takes the keyboard while it is up: Enter
        // exports and Esc cancels; the rest of the keys and text are
        // held back from the panes and handed to the dialog (#64).
        if let Some(d) = &mut self.export {
            let focus = match ctx.memory(|m| m.focused()) {
                None => export::Focus::Nothing,
                Some(id) if d.text_ids.contains(&id) => export::Focus::Text,
                Some(_) => export::Focus::Button,
            };
            let keys = ctx.input_mut(|i| {
                let (keys, rest) = std::mem::take(&mut i.events).into_iter().partition(|e| {
                    matches!(
                        e,
                        Event::Key { .. }
                            | Event::Text(_)
                            | Event::Paste(_)
                            | Event::Copy
                            | Event::Cut
                            | Event::Ime(_)
                    )
                });
                i.events = rest;
                keys
            });
            for e in keys {
                if let Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = &e
                    && modifiers.is_none()
                    && let Some(a) = export::key_action(*key, focus)
                {
                    d.action = Some(a);
                    continue;
                }
                d.input.push(e);
            }
            return;
        }
        // Browse for the path string under the code cursor (#99), before the
        // File shortcuts: Ctrl+O would take it.
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::O)) {
            self.code_path(None);
        }
        // Global shortcuts: the File menu's (#48), then the editor's.
        if let Some(op) = ctx.input_mut(Op::consume) {
            self.file_op = Some(op);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::P)) {
            self.overlay = Overlay::Palette {
                query: String::new(),
                selected: 0,
            };
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            self.bake(None);
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::E)) {
            self.toggle_code();
        }
        if !self.insert {
            self.history.end_typing();
        }
        if !matches!(self.overlay, Overlay::None)
            || self.canvas.wants_keys()
            || self.param_typing.is_some()
            || self.code_rename.is_some()
            || colorpick::has_keyboard(ctx)
        {
            return;
        }
        if self.insert {
            // A Ctrl+`, or a copy / cut / paste after other keys, typed in
            // INSERT is split like replayed input, so the keys before it
            // are applied first (#44).
            let split = ctx.input(|i| keys::needs_split(&i.events));
            self.insert_keys(ctx, replayed || split);
        }
        if !self.insert {
            self.normal_keys(ctx);
        }
        if self.insert {
            // A completion key typed after text in one frame waits for the
            // list that text filters (#57).
            let events = ctx.input_mut(|i| std::mem::take(&mut i.events));
            let (now, mut later) = keys::split_at_popup_key(events);
            ctx.input_mut(|i| i.events = now);
            if !later.is_empty() {
                later.append(&mut self.replay);
                self.defer(ctx, later);
            }
        }
    }

    /// INSERT mode: undo / redo, then the code pane types the rest.
    fn insert_keys(&mut self, ctx: &egui::Context, replayed: bool) {
        // Replayed input is handled one segment per frame, so text typed
        // before an Escape or an undo lands before it acts (#27).
        if replayed {
            let mut events = ctx.input_mut(|i| std::mem::take(&mut i.events));
            // An Esc replayed while the completion list is open closes the
            // list; INSERT stays (#57).
            if self.complete.is_open(self.typing_id())
                && events.first().is_some_and(keys::is_escape)
            {
                events.remove(0);
                self.complete.close();
            }
            match keys::split_insert(events) {
                Replay::Leave(rest) => {
                    // egui handles Escape before the frame starts, so a
                    // replayed one is applied here.
                    self.leave_insert(ctx);
                    self.node_edit = None;
                    ctx.input_mut(|i| i.events = rest);
                    return;
                }
                Replay::Toggle(rest) => {
                    self.toggle_off(ctx);
                    ctx.input_mut(|i| i.events = rest);
                    return;
                }
                Replay::Type { now, later } => {
                    ctx.input_mut(|i| i.events = now);
                    self.defer(ctx, later);
                    let id = self.typing_id();
                    ctx.memory_mut(|m| m.request_focus(id));
                }
            }
        }
        // F2 in the code pane renames the name under the cursor (#172).
        if self.node_edit.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F2)) {
            self.start_code_rename(true);
            return;
        }
        // Undo / redo, consumed here before the code pane's TextEdit runs,
        // so its private undoer never touches the buffer.
        // Most specific first: `consume_key` ignores an extra Shift.
        let redo = ctx.input_mut(|i| {
            i.count_and_consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                + i.count_and_consume_key(Modifiers::COMMAND, Key::Y)
        });
        let undo = ctx.input_mut(|i| i.count_and_consume_key(Modifiers::COMMAND, Key::Z));
        for _ in 0..undo {
            self.undo();
        }
        for _ in 0..redo {
            self.redo();
        }
    }

    /// Back to NORMAL: the typing field lets the keyboard go.
    fn leave_insert(&mut self, ctx: &egui::Context) {
        self.insert = false;
        self.history.end_typing();
        ctx.memory_mut(|m| m.surrender_focus(self.typing_id()));
    }

    /// Ctrl+` from INSERT (#44, #194): back to NORMAL like Escape. A node
    /// editor stays open, paused; typing in the code pane closes the pane,
    /// with the edit compiled now rather than after the debounce.
    fn toggle_off(&mut self, ctx: &egui::Context) {
        self.leave_insert(ctx);
        match keys::toggle_off(self.node_edit.is_some()) {
            ToggleOff::PauseNodeEditor => {
                if let Some(ne) = &mut self.node_edit {
                    ne.paused = true;
                }
            }
            ToggleOff::CloseCodePane => {
                self.complete.close();
                self.code_open = false;
                self.flush();
            }
        }
    }

    /// NORMAL mode: keys drive params, outputs and the preview. Handled in
    /// order; a key that enters INSERT (or opens the command line) hands the
    /// rest of the frame to that text field (#27, #44).
    fn normal_keys(&mut self, ctx: &egui::Context) {
        // In NORMAL no text field has the keyboard, so anything focused is
        // a button or menu entry reached with Tab (#58).
        self.button_focus = ctx.memory(|m| m.focused().is_some());
        let events = ctx.input_mut(|i| std::mem::take(&mut i.events));
        // Tab may open the add-node palette (#13): what follows it waits a
        // frame, for the palette's text field.
        let (events, after_tab) = keys::split_at_tab(events);
        let split = keys::split_normal(events, |e| self.normal_event(e));
        let mut queue = split.keep;
        queue.extend(split.insert);
        ctx.input_mut(|i| i.events = queue);
        let mut later = split.later;
        later.extend(after_tab);
        self.defer(ctx, later);
    }

    /// Replays `events` next frame.
    fn defer(&mut self, ctx: &egui::Context, events: Vec<Event>) {
        if !events.is_empty() {
            self.replay = events;
            ctx.request_repaint();
        }
    }

    /// One NORMAL-mode event; see [`keys::split_normal`].
    fn normal_event(&mut self, e: &Event) -> Normal {
        match e {
            Event::Text(t) => {
                for c in t.chars() {
                    self.normal_char(c);
                }
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if (modifiers.is_none() || *modifiers == Modifiers::SHIFT)
                && !(self.button_focus && matches!(key, Key::Enter | Key::Space)) =>
            {
                match key {
                    Key::Space => self.force_rebake(),
                    Key::ArrowUp => self.move_param_row(-1),
                    Key::ArrowDown => self.move_param_row(1),
                    Key::ArrowLeft => self.nudge_param(if modifiers.shift { -10.0 } else { -1.0 }),
                    Key::ArrowRight => self.nudge_param(if modifiers.shift { 10.0 } else { 1.0 }),
                    Key::Enter => match self.picked_node() {
                        Some(i) if self.node_edit.is_none() => self.open_node_edit(i, Expand::Code),
                        _ => self.insert_mode(),
                    },
                    // With nodes selected, F2 is the canvas's (#17).
                    Key::F2 if self.code_f2() => self.start_code_rename(false),
                    _ => return Normal::Keep,
                }
            }
            // Ctrl+` (or Ctrl+~) enters INSERT at the last cursor (#44).
            e if keys::is_toggle(e) => self.insert_mode(),
            // Undo / redo in order with the other NORMAL keys, so one typed
            // after `i` in the same frame is replayed after the text.
            Event::Key {
                key: Key::R,
                pressed: true,
                modifiers,
                ..
            } if modifiers.matches_logically(Modifiers::COMMAND) => self.redo(),
            e => match keys::history_key(e) {
                Some(HistoryKey::Undo) => self.undo(),
                Some(HistoryKey::Redo) => self.redo(),
                None => return Normal::Keep,
            },
        }
        if self.insert || self.code_rename.is_some() || matches!(self.overlay, Overlay::Command(_))
        {
            Normal::Insert
        } else {
            Normal::Done
        }
    }

    /// The text field INSERT types into: the node editor when one is open,
    /// else the code pane.
    fn typing_id(&self) -> Id {
        Id::unique(if self.node_edit.is_some() {
            NODE_CODE_ID
        } else {
            CODE_ID
        })
    }

    /// The one selected canvas node, when it has code to edit (any node
    /// but `uv`).
    fn picked_node(&self) -> Option<usize> {
        let k = self.canvas.single_pick()?;
        self.graph
            .nodes
            .iter()
            .position(|n| canvas::key(n) == *k && n.stmt.is_some())
    }

    /// Enter INSERT at the last cursor: in the node editor when one is open
    /// (paused by Ctrl+`), else in the code pane, opening it if hidden.
    fn insert_mode(&mut self) {
        self.insert = true;
        if let Some(ne) = &mut self.node_edit {
            ne.paused = false;
            ne.sync_cursor = true;
            ne.settle = ne.settle.max(1);
            return;
        }
        self.code_open = true;
        self.jump
            .get_or_insert(doc::byte_to_char(&self.doc.text, self.cursor));
    }

    /// Show or hide the code pane; hiding it leaves INSERT.
    /// Show or hide every node thumbnail (#86): a view setting, kept across
    /// runs with the pane sizes. Hidden thumbnails are not baked.
    fn set_thumbs_hidden(&mut self, hidden: bool) {
        self.thumbs.set_hidden(hidden);
        if self.doc.thumbs_hidden != hidden {
            self.doc.thumbs_hidden = hidden;
            self.doc.changed();
            self.after_compile();
        }
    }

    fn toggle_thumbs(&mut self) {
        self.flush();
        let hidden = !self.thumbs.hidden();
        self.set_thumbs_hidden(hidden);
        let what = if hidden { "hid" } else { "showed" };
        self.message = Some((format!("{what} all previews · p toggles"), OK));
    }

    fn toggle_code(&mut self) {
        self.code_open = !self.code_open;
        if !self.code_open {
            self.insert = false;
        }
    }

    fn normal_char(&mut self, c: char) {
        let g = std::mem::take(&mut self.pending_g);
        match c {
            'i' => self.insert_mode(),
            'a' | 'A' | 'I' | 'o' | 'O' => {
                self.enter = lines::Enter::from_char(c);
                self.insert_mode();
            }
            ':' => self.overlay = Overlay::Command(String::new()),
            '?' => self.overlay = Overlay::Help,
            't' => self.tile = self.tile % 3 + 1,
            'c' => {
                self.channel = self.channel.next();
                self.texture_dirty = true;
            }
            'j' => self.move_param_row(1),
            'k' => self.move_param_row(-1),
            'h' => self.nudge_param(-1.0),
            'l' => self.nudge_param(1.0),
            'H' => self.nudge_param(-10.0),
            'L' => self.nudge_param(10.0),
            'g' if g => self.select_param_row(0),
            'g' => self.pending_g = true,
            'd' if g => self.goto_definition(),
            'u' => self.undo(),
            'f' => self.canvas.request_fit(),
            'p' => self.toggle_thumbs(),
            'e' => self.toggle_code(),
            'G' => self.select_param_row(usize::MAX),
            '1'..='9' => self.set_output(c as usize - '1' as usize),
            _ => {}
        }
    }

    // ---- panes ------------------------------------------------------------

    /// Every diagnostic with a location, as the code pane draws them.
    fn diag_list(&self) -> Vec<nodecode::Diag> {
        self.doc
            .compiled
            .diagnostics
            .iter()
            .filter_map(|d| {
                d.primary
                    .as_ref()
                    .map(|l| (l.span.range(), d.severity, d.message.clone()))
            })
            .collect()
    }

    fn code_pane(&mut self, ui: &mut Ui) {
        let diags = self.diag_list();
        let id = Id::unique(CODE_ID);
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            let text = buf.as_str();
            let job = code_layout(text, &diags, swatch_space(ui), edit_cursor(ui, id, text));
            ui.ctx().fonts_mut(|f| f.layout_job(job))
        };
        if let Some(old) = self.remap.take()
            && let Some(mut state) = egui::text_edit::TextEditState::load(ui.ctx(), id)
            && let Some(r) = state.cursor.char_range()
        {
            let r = carry_selection(&old, &self.doc.text, r);
            state.cursor.set_char_range(Some(r));
            state.store(ui.ctx(), id);
        }
        if let Some(ch) = self.jump.take() {
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(CCursorRange::one(CCursor::new(ch))));
            state.store(ui.ctx(), id);
            if self.insert && self.node_edit.is_none() {
                ui.ctx().memory_mut(|m| m.request_focus(id));
            }
        }
        if let Some((p, s)) = self.mirror.take() {
            let text = &self.doc.text;
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(doc::byte_to_char(text, s)),
                CCursor::new(doc::byte_to_char(text, p)),
            )));
            state.store(ui.ctx(), id);
        }
        if ui.memory(|m| m.has_focus(id)) {
            let ctx = ui.ctx().clone();
            let state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
            let text = self.doc.text.clone();
            let sel = state
                .cursor
                .char_range()
                .map_or((self.cursor, self.cursor), |r| {
                    (
                        doc::char_to_byte(&text, r.primary.index.into()),
                        doc::char_to_byte(&text, r.secondary.index.into()),
                    )
                });
            if let Some((new, at, step)) = self.line_keys(&ctx, &text, sel) {
                let before = self.snapshot();
                match step {
                    Some(label) => self.history.record(before, Some(label.into())),
                    None => self.history.typed(before, &new, at, Instant::now()),
                }
                self.doc.text = new;
                self.cursor = at;
                self.pending = Some(Instant::now());
                let mut state = state;
                let ch = CCursor::new(doc::byte_to_char(&self.doc.text, at));
                state.cursor.set_char_range(Some(CCursorRange::one(ch)));
                state.store(&ctx, id);
            }
            // The completion list's keys (#57); accepting is one undo step.
            let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
            let at = state.cursor.char_range().map_or(self.cursor, |r| {
                doc::char_to_byte(&self.doc.text, r.primary.index.into())
            });
            if let Some((ins, name)) =
                self.complete
                    .keys(&ctx, id, &self.doc.text, at, &self.doc.compiled)
            {
                let (new, sel) = ins.apply(&self.doc.text);
                let before = self.snapshot();
                self.history
                    .record(before, Some(format!("completed {name}")));
                self.doc.text = new;
                self.cursor = sel.end;
                self.pending = Some(Instant::now());
                let text = &self.doc.text;
                state.cursor.set_char_range(Some(CCursorRange::two(
                    CCursor::new(doc::byte_to_char(text, sel.start)),
                    CCursor::new(doc::byte_to_char(text, sel.end)),
                )));
                state.store(&ctx, id);
            }
        }
        let line_count = self.doc.text.matches('\n').count() + 1;
        let (cur_line, _) = doc::line_col(&self.doc.text, self.cursor);
        let gutter_w = theme::char_width(ui) * (line_count.to_string().len().max(2) as f32 + 2.0);
        egui::ScrollArea::both()
            .id_salt("code-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal_top(|ui| {
                    let mut job = LayoutJob::default();
                    for n in 1..=line_count {
                        let (mark, color) = if n == cur_line {
                            ("▌", ACCENT)
                        } else {
                            (" ", DIM)
                        };
                        let w = line_count.to_string().len().max(2);
                        job.append(&format!("{mark}{n:>w$}\n"), 0.0, fmt(color));
                    }
                    let g = ui.ctx().fonts_mut(|f| f.layout_job(job));
                    let (r, _) = ui.allocate_exact_size(vec2(gutter_w, g.size().y), Sense::hover());
                    ui.painter().galley(r.min, g, TEXT);
                    let before = self.doc.text.clone();
                    let cursor_before = self.cursor;
                    let out = egui::TextEdit::multiline(&mut self.doc.text)
                        .id(id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(line_count.max(20))
                        .event_filter(complete::filter(self.complete.is_open(id)))
                        .layouter(&mut layouter)
                        .show(ui);
                    let resp = &out.response.response;
                    if resp.has_focus() {
                        self.insert = true;
                    } else if self.insert
                        && self.node_edit.is_none()
                        && (resp.lost_focus() || !ui.ctx().memory(|m| m.focused().is_some()))
                    {
                        self.insert = false;
                    }
                    if let Some(r) = out.cursor_range {
                        self.cursor = doc::char_to_byte(&self.doc.text, r.primary.index.into());
                    }
                    let changed = self.doc.text != before;
                    let shrank = self.doc.text.len() < before.len();
                    if changed {
                        let now = Instant::now();
                        let before = Snapshot {
                            text: before,
                            cursor: cursor_before,
                        };
                        self.history.typed(before, &self.doc.text, self.cursor, now);
                        self.pending = Some(now);
                    }
                    if out.response.response.has_focus() {
                        let moved = self.cursor != cursor_before;
                        let text = self.doc.text.clone();
                        self.complete_after(ui, id, &out, (changed, shrank, moved), &text, |b| b);
                    } else if self.complete.is_open(id) {
                        self.complete.close();
                    }
                    self.code_swatches(ui, &out);
                    self.code_rename_field(ui, &out);
                    // Inline diagnostics at the end of each offending line.
                    paint_diags(ui, &out, &self.doc.text, &diags);
                    agent::paint_code_marks(ui, &out, &self.doc.text, &self.code_marks());
                    let text = self.doc.text.clone();
                    self.code_hover(ui, &out, &text, &|b| b);
                });
            });
    }

    /// The completion popup and signature hint of the text field `id` after
    /// it ran (#57): `field` is its text and `to_file` maps its bytes to the
    /// file's; `edit` says whether this frame changed its text, shortened
    /// it, or moved its cursor.
    fn complete_after(
        &mut self,
        ui: &Ui,
        id: Id,
        out: &egui::text_edit::TextEditOutput,
        (changed, shrank, moved): (bool, bool, bool),
        field: &str,
        to_file: impl Fn(usize) -> usize,
    ) {
        let ctx = ui.ctx().clone();
        let Some(r) = out.cursor_range else {
            self.complete.close();
            return;
        };
        let typed = ctx.input(|i| complete::typed(&i.events, changed, shrank, moved));
        let at = to_file(doc::char_to_byte(field, r.primary.index.into()));
        let (site, list) = self
            .complete
            .after(id, typed, &self.doc.text, at, &self.doc.compiled);
        let caret = out
            .galley
            .pos_from_cursor(r.primary)
            .translate(out.galley_pos.to_vec2());
        let (g, file, src) = (&self.graph, &self.doc.compiled.file, &self.doc.text);
        let above = self
            .complete
            .show(&ctx, caret, &list, |c| complete::tip(c, g, file, src));
        if let Some(call) = &site.call {
            complete::show_hint(&ctx, caret, call, above, (file, src));
        }
        let open = self.complete.is_open(id);
        ctx.memory_mut(|m| m.set_focus_lock_filter(id, complete::filter(open)));
    }

    /// The line-wise keys of the text field that has the keyboard, over its
    /// `text` and selection `sel` (bytes): a pending vim `a A I o O` (#44),
    /// then Ctrl+C / Ctrl+X / Ctrl+V with nothing selected, VS Code style.
    /// Returns the field's new text and cursor, and the label of an edit
    /// that is an undo step of its own (a line cut or paste); without one,
    /// it is typing that the keys after it join (`o`, `O`). A line
    /// clipboard event handled here is taken out of the input.
    fn line_keys(
        &mut self,
        ctx: &egui::Context,
        text: &str,
        sel: (usize, usize),
    ) -> Option<(String, usize, Option<&'static str>)> {
        if let Some(how) = self.enter.take() {
            let (new, at) = lines::enter(text, sel.0, how);
            return Some((new.unwrap_or_else(|| text.to_owned()), at, None));
        }
        let last = self.line_clip.clone();
        let mut done = None;
        let mut forget = false;
        ctx.input_mut(|i| {
            let mut k = 0;
            while k < i.events.len() {
                let ev = match &i.events[k] {
                    Event::Copy => Clip::Copy,
                    Event::Cut => Clip::Cut,
                    Event::Paste(t) => Clip::Paste(t.clone()),
                    _ => {
                        k += 1;
                        continue;
                    }
                };
                if done.is_some() {
                    break;
                }
                match lines::clip(text, sel, &ev, last.as_deref()) {
                    Some(a) => {
                        i.events.remove(k);
                        done = Some((a, matches!(ev, Clip::Cut)));
                    }
                    None => {
                        // A copy or cut of a selection replaces the line on
                        // the clipboard: it pastes at the cursor again.
                        if matches!(ev, Clip::Copy | Clip::Cut) {
                            forget = true;
                        }
                        k += 1;
                    }
                }
            }
        });
        if forget {
            self.line_clip = None;
        }
        let (a, cut) = done?;
        if let Some(c) = a.copied {
            ctx.copy_text(c.clone());
            self.line_clip = Some(c);
        }
        let label = if cut { "cut line" } else { "pasted line" };
        (a.text != text).then_some((a.text, a.cursor, Some(label)))
    }

    /// Colour swatches in a code text field (#50): one in the room
    /// `code_layout` leaves before each colour literal of `text` (the field's
    /// own text); a click opens the colour picker under it. Returns the pick,
    /// if any (the literal's span in `text` and its new text, in the literal's
    /// own form), and the picker's rectangle while it is open.
    fn text_swatches(
        &mut self,
        ui: &Ui,
        out: &egui::text_edit::TextEditOutput,
        text: &str,
        host: SwatchHost,
        title: &str,
        to_file: &dyn Fn(usize) -> usize,
    ) -> (Option<(isoline_lang::Span, String)>, Option<Rect>) {
        let space = swatch_space(ui);
        let painter = ui.painter_at(out.response.response.rect);
        let mut open = None;
        for (span, hex) in widgets::color_literals(text) {
            let start = span.start as usize;
            let pos = out
                .galley
                .pos_from_cursor(CCursor::new(doc::byte_to_char(text, start)));
            let glyph = out.galley_pos + pos.left_top().to_vec2();
            let h = pos.height();
            let r = Rect::from_min_max(
                pos2(glyph.x - space + 2.0, glyph.y + h * 0.2),
                pos2(glyph.x - 3.0, glyph.y + h * 0.8),
            );
            let id = Id::unique(("isoline-code-swatch", host, start));
            let resp = ui.interact(r, id, Sense::click());
            let mine = self
                .code_picker
                .is_some_and(|(o, s, _)| o == host && s == start);
            let stroke = if mine || resp.hovered() {
                Stroke::new(1.5, ACCENT)
            } else {
                Stroke::new(1.0, theme::BORDER)
            };
            painter.rect(
                r,
                CornerRadius::same(2),
                canvas::rgba_color(hex.rgba),
                stroke,
                egui::StrokeKind::Inside,
            );
            if resp.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                self.code_picker = (!mine).then_some((host, start, true));
            }
            if self
                .code_picker
                .is_some_and(|(o, s, _)| o == host && s == start)
            {
                open = Some((span, hex, r.left_bottom()));
            }
        }
        let Some((span, hex, at)) = open else {
            if self.code_picker.is_some_and(|(o, _, _)| o == host) {
                self.code_picker = None;
            }
            return (None, None);
        };
        let fresh = self
            .code_picker
            .as_mut()
            .is_some_and(|(_, _, f)| std::mem::take(f));
        let mut rgba = hex.rgba;
        let (ln, col) = doc::line_col(&self.doc.text, to_file(span.start as usize));
        let pop = colorpick::popup(
            ui.ctx(),
            at + vec2(0.0, 4.0),
            &format!("{title}{ln}:{col}"),
            &mut rgba,
            hex.alpha(),
            &colorpick::palette(&self.doc.text),
            fresh,
        );
        if pop.close {
            self.code_picker = None;
        }
        let pick = (pop.changed && rgba != hex.rgba).then(|| (span, hex.write(rgba)));
        (pick, Some(pop.rect))
    }

    /// The help tooltip for what the pointer rests on in a code field (#40):
    /// a diagnostic's message on its underline, else the identifier's
    /// ([`help::ident`]: the node, builtin or implicit value it names).
    /// `text` is the field's text and `to_file` maps its bytes to the file.
    /// egui's tooltip delay applies; nothing shows while a button is down.
    fn code_hover(
        &self,
        ui: &Ui,
        out: &egui::text_edit::TextEditOutput,
        text: &str,
        to_file: &dyn Fn(usize) -> usize,
    ) {
        let resp = &out.response.response;
        if !resp.hovered() || ui.input(|i| i.pointer.any_down()) {
            return;
        }
        let Some(p) = ui.ctx().pointer_hover_pos() else {
            return;
        };
        let Some(byte) = char_under(out, text, p) else {
            return;
        };
        let at = to_file(byte);
        let diag = self
            .doc
            .compiled
            .diagnostics
            .iter()
            .find(|d| {
                d.primary.as_ref().is_some_and(|l| {
                    let r = l.span.range();
                    r.contains(&at) || (r.is_empty() && r.start == at)
                })
            })
            .map(|d| d.message.clone());
        let tip =
            diag.or_else(|| help::ident(&self.graph, &self.doc.compiled.file, &self.doc.text, at));
        // A path string (#99): how to browse or convert it.
        let tip = match crate::pathops::path_at(&self.doc.compiled.file, at) {
            Some(p) => {
                let how = format!(
                    "{}
Ctrl+Shift+O (NORMAL): choose a file
:path relative · :path absolute",
                    p.text
                );
                Some(match tip {
                    Some(t) => format!(
                        "{t}

{how}"
                    ),
                    None => how,
                })
            }
            None => tip,
        };
        if let Some(t) = tip {
            resp.clone().on_hover_ui_at_pointer(|ui| {
                ui.label(egui::RichText::new(t).monospace());
            });
        }
    }

    /// The code pane's colour swatches (#50): a pick rewrites only that
    /// literal; one press-drag-release in the picker is one undo step.
    fn code_swatches(&mut self, ui: &Ui, out: &egui::text_edit::TextEditOutput) {
        let text = self.doc.text.clone();
        let (Some((span, new)), _) =
            self.text_swatches(ui, out, &text, SwatchHost::Code, "colour ", &|b| b)
        else {
            return;
        };
        if let Ok(t) = widgets::set_span(&self.doc.text, span, &new) {
            let (ln, col) = doc::line_col(&self.doc.text, span.start as usize);
            let label = format!("set colour {ln}:{col}");
            let down = ui.ctx().input(|i| i.pointer.any_down());
            let before = self.snapshot();
            self.literal_run
                .edit(&mut self.history, before, label.clone(), down);
            self.doc.text = t;
            self.doc.changed();
            self.after_compile();
            self.message = Some((format!("{label} = {new} · u to undo"), OK));
        }
    }

    fn graph_canvas(&mut self, ui: &mut Ui, rect: Rect) {
        let file = &self.doc.compiled.file;
        let mut selected = self.doc.statement_at(self.cursor).or_else(|| {
            let j = file.errors.iter().position(|e| {
                (e.span.start as usize..=e.span.end as usize).contains(&self.cursor)
            })?;
            Some(file.stmts.len() + j)
        });
        if self.graph.stale {
            // The graph's statement indices are from the last text that
            // parsed: go through the node's name and kind.
            selected = selected.and_then(|s| {
                let st = file.stmts.get(s)?;
                self.graph
                    .nodes
                    .iter()
                    .find(|n| n.name == st.name.name && n.kind == Some(st.kind))?
                    .stmt
            });
        }
        let subtitles: Vec<String> = self.graph.nodes.iter().map(graph::subtitle).collect();
        // Whether a wire may go into an input row (a block input, a call
        // argument or an expression's name, #85): the edit is made on a
        // scratch copy and checked (docs/guides/editor.md).
        let (doc, g) = (&self.doc, &self.graph);
        let mut check = |from: usize, out: usize, to: usize, input: usize| {
            if g.stale || g.recovered {
                return Err("fix the parse error to wire nodes".to_string());
            }
            let (Some(stmt), Some(row)) = (g.nodes[to].stmt, args::row(&g.nodes[to], input)) else {
                return Err("no such input".to_string());
            };
            let src = ports::source(&g.nodes, from, out);
            let types = (
                g.nodes[from].outputs.get(out).and_then(|p| p.ty),
                g.nodes[to].inputs.get(input).and_then(|p| p.ty),
            );
            args::try_connect_row(&doc.text, &doc.compiled, &src, stmt, &row, types).map(|_| ())
        };
        self.canvas.keys = !self.insert
            && self.node_edit.is_none()
            && self.code_rename.is_none()
            && matches!(self.overlay, Overlay::None)
            && !colorpick::has_keyboard(ui.ctx());
        self.canvas.colours = colorpick::palette(&self.doc.text);
        self.canvas.graph_dir = self.graph_dir();
        // A node's help tooltip (#40), from the same function the code pane
        // uses for the name it defines.
        let tip = |i: usize| help::node(g, i, &doc.compiled.file, &doc.text);
        let mut out = self.canvas.show(
            ui,
            rect,
            &self.graph,
            &subtitles,
            selected,
            &mut check,
            &tip,
        );
        self.canvas_rect = rect;
        self.screen = out.screen.clone();
        self.hover = out.hover;
        self.paint_node_marks(ui, rect);
        if self.graph.stale {
            let file = &self.doc.compiled.file;
            out.select = out.select.and_then(|s| {
                let n = self.graph.nodes.iter().find(|n| n.stmt == Some(s))?;
                canvas::stmt_of(file, &canvas::key(n))
            });
        }
        if let Some(s) = out.select {
            self.select_stmt(s);
        }
        if let Some((s, expr)) = out.edit_code {
            self.edit_in_code(s, &expr);
        }
        if out.transients {
            self.graph.set_transients(self.canvas.transients());
        }
        if let Some(w) = out.wire {
            self.wire(w, out.adopt);
        }
        if let Some(why) = out.refused {
            self.message = Some((why, WARNING));
        }
        if !out.place.is_empty() || !out.instances.is_empty() {
            self.place(out.place, out.instances);
        }
        if !out.delete_implicit.is_empty() {
            self.delete_implicit(out.delete_implicit);
        }
        if let Some((stmt, want)) = out.preview {
            self.set_preview(stmt, want);
        }
        if out.toggle_previews {
            self.toggle_thumbs();
        }
        if let Some(a) = out.add {
            self.add_node(a);
        }
        if let Some(op) = out.op {
            self.node_op(op);
        }
        if let Some(t) = self.clipboard_out.take() {
            ui.ctx().copy_text(t);
        }
        if let Some((n, k)) = out.path_pick {
            self.pick_path(n, k);
        }
        if let Some((n, k, m)) = out.path_convert {
            self.convert_path(n, k, m);
        }
        if let Some(d) = out.drop_files.take() {
            self.drop_files(d);
        }
        let down = ui.ctx().input(|i| i.pointer.any_down());
        if let Some(c) = out.literal {
            self.set_literal(c, down);
        }
        if let Some(a) = out.attr {
            self.set_node_attr(a, down);
        }
        if !down {
            self.literal_run.end();
        }
        if let Some((i, e)) = out.expand {
            self.open_node_edit(i, e);
        }
        self.node_editor(ui, rect, &out.screen);
    }

    // ---- node editor (#15) ------------------------------------------------

    /// Open the code editor on node `i`: a block's body or whole item, or a plain `let`, `param` or `out`'s whole statement (#47). It
    /// takes the keyboard in INSERT.
    fn open_node_edit(&mut self, i: usize, e: Expand) {
        self.flush();
        if self.graph.stale || !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error to expand nodes".into(), WARNING));
            return;
        }
        let Some(n) = self.graph.nodes.get(i) else {
            return;
        };
        let text = &self.doc.text;
        let c = &self.doc.compiled;
        let block = || c.blocks.iter().find(|b| Some(b.stmt) == n.stmt);
        let found = match (n.kind, e) {
            (Some(StmtKind::Block), Expand::Code) => {
                block().map(|b| (Kind::Body, nodecode::body_region(text, b.body_span)))
            }
            (Some(StmtKind::Block), Expand::Whole) => n
                .stmt
                .and_then(|s| c.file.stmts.get(s))
                .map(|s| (Kind::Item, stmt_region(s))),
            (Some(StmtKind::Let | StmtKind::Param | StmtKind::Out), _) => n
                .stmt
                .and_then(|s| c.file.stmts.get(s))
                .map(|s| (Kind::Statement, stmt_region(s))),
            (None, _) => match n.stmt.and_then(|s| graph::item(&c.file, s)) {
                Some(graph::Item::Error(e)) => {
                    Some((Kind::Broken, nodecode::broken_region(text, e)))
                }
                _ => None,
            },
            _ => None,
        };
        let Some((kind, region)) = found else {
            self.message = Some((format!("`{}` has no code to edit here", n.name), DIM));
            return;
        };
        self.message = Some((
            format!(
                "editing {} of {} · Esc{} closes",
                kind.label(),
                n.name,
                if kind.one_line() { " or Enter" } else { "" }
            ),
            DIM,
        ));
        self.node_edit = Some(NodeEdit {
            kind,
            region,
            key: canvas::key(n),
            seen: self.doc.text.clone(),
            fresh: true,
            settle: 2,
            sync_cursor: true,
            select: None,
            mirrored: None,
            anchor: Rect::NOTHING,
            paused: false,
        });
        self.insert = true;
        self.history.end_typing();
    }

    /// Follow the node editor's region through a change to the text made
    /// elsewhere (an undo, a canvas edit). With `parsed`, the text just
    /// compiled: read the region's ends and the node's name from the spans.
    fn track_node_edit(&mut self, parsed: bool) {
        let Some(mut ne) = self.node_edit.take() else {
            return;
        };
        let text = &self.doc.text;
        let mut lost = false;
        if ne.seen != *text {
            match nodecode::shift(&ne.region, &ne.seen, text) {
                Some(r) => ne.region = r,
                None => lost = true,
            }
            ne.seen = text.clone();
        }
        if parsed && self.canvas.parse_ok() {
            let c = &self.doc.compiled;
            let at = ne.region.start;
            let found = match ne.kind {
                Kind::Body => c
                    .blocks
                    .iter()
                    .find(|b| b.span.start as usize <= at && at <= b.span.end as usize)
                    .map(|b| {
                        let r = nodecode::body_region(text, b.body_span);
                        (r, b.name.clone(), "block")
                    }),
                Kind::Statement | Kind::Item | Kind::Broken => c
                    .file
                    .stmts
                    .iter()
                    .find(|s| {
                        let fits = match ne.kind {
                            Kind::Item => s.kind == StmtKind::Block,
                            // Fixed: it becomes the statement it now is.
                            Kind::Broken => !matches!(s.kind, StmtKind::Set | StmtKind::Fn),
                            _ => {
                                matches!(s.kind, StmtKind::Let | StmtKind::Param | StmtKind::Out)
                            }
                        };
                        fits && s.span.start as usize <= at && at <= s.span.end as usize
                    })
                    .map(|s| (stmt_region(s), s.name.name.clone(), s.kind.keyword()))
                    // Still (or newly) broken: follow it as an error node.
                    .or_else(|| {
                        let e =
                            c.file.errors.iter().find(|e| {
                                e.span.start as usize <= at && at <= e.span.end as usize
                            })?;
                        Some((
                            nodecode::broken_region(text, e),
                            graph::broken_name(e),
                            canvas::ERROR_KIND,
                        ))
                    }),
            };
            match found {
                Some((r, name, kind)) => {
                    // Keep the indent the editor shows the body with.
                    ne.region.start = r.start;
                    ne.region.end = r.end;
                    if ne.kind == Kind::Broken && kind != canvas::ERROR_KIND {
                        ne.kind = if kind == "block" {
                            Kind::Item
                        } else {
                            Kind::Statement
                        };
                    } else if ne.kind != Kind::Body && kind == canvas::ERROR_KIND {
                        ne.kind = Kind::Broken;
                    }
                    ne.key = NodeKey { name, kind };
                    lost = false;
                }
                None => lost = true,
            }
        }
        if lost {
            self.message = Some(("the node's code moved; closed its editor".into(), DIM));
            return;
        }
        self.node_edit = Some(ne);
    }

    /// Close the node editor (Esc, Enter on a one-line editor, a click
    /// outside it). INSERT stays only if the code pane took the keyboard.
    fn close_node_edit(&mut self, ctx: &egui::Context) {
        self.node_edit = None;
        self.history.end_typing();
        ctx.memory_mut(|m| m.surrender_focus(Id::unique(NODE_CODE_ID)));
        self.insert = ctx.memory(|m| m.has_focus(Id::unique(CODE_ID)));
    }

    /// Draw the node editor under its node and apply what was typed: one
    /// rewrite of its region per keystroke, through the shared history.
    fn node_editor(&mut self, ui: &mut Ui, clip: Rect, screen: &[Rect]) {
        self.track_node_edit(false);
        let Some(mut ne) = self.node_edit.take() else {
            return;
        };
        let ctx = ui.ctx().clone();
        if let Some(r) = self
            .graph
            .nodes
            .iter()
            .position(|n| canvas::key(n) == ne.key)
            .and_then(|i| screen.get(i))
        {
            ne.anchor = *r;
        }
        let id = Id::unique(NODE_CODE_ID);
        let region = ne.region.clone();
        let shown = nodecode::display(&self.doc.text, &region);
        let mut buf = shown.clone();
        let diags = nodecode::diags_in(&self.doc.text, &region, &self.diag_list());
        if ne.fresh || ne.sync_cursor {
            let inside = (region.start..=region.end).contains(&self.cursor);
            let at = if inside {
                nodecode::to_display(&self.doc.text, &region, self.cursor)
            } else if ne.kind.one_line() {
                shown.len()
            } else {
                0
            };
            let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
            let ch = CCursor::new(doc::byte_to_char(&shown, at));
            state.cursor.set_char_range(Some(CCursorRange::one(ch)));
            // A quick expression's placeholder, selected to type over (#87).
            if let Some((s, e)) = ne.select.take()
                && (region.start..=region.end).contains(&s)
                && (region.start..=region.end).contains(&e)
            {
                let d = |b| {
                    let at = nodecode::to_display(&self.doc.text, &region, b);
                    CCursor::new(doc::byte_to_char(&shown, at))
                };
                state
                    .cursor
                    .set_char_range(Some(CCursorRange::two(d(s), d(e))));
            }
            state.store(&ctx, id);
            ne.sync_cursor = false;
            ne.mirrored = None;
        }
        let settling = ne.settle > 0 && !ne.paused;
        if settling {
            ctx.memory_mut(|m| m.request_focus(id));
            if !ctx.input(|i| i.pointer.any_down()) {
                ne.settle -= 1;
            }
            ctx.request_repaint();
        }
        let focused_before = ctx.memory(|m| m.has_focus(id));
        // The completion list's keys (#57), before Esc and Enter act on the
        // editor; accepting is one undo step.
        let mut line_step: Option<String> = None;
        if focused_before {
            let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
            let d = state
                .cursor
                .char_range()
                .map_or(0, |r| doc::char_to_byte(&buf, r.primary.index.into()));
            let at = nodecode::to_file(&self.doc.text, &region, d);
            if let Some((ins, name)) =
                self.complete
                    .keys(&ctx, id, &self.doc.text, at, &self.doc.compiled)
            {
                let text = &self.doc.text;
                let a = nodecode::to_display(text, &region, ins.range.start);
                let b = nodecode::to_display(text, &region, ins.range.end).max(a);
                buf.replace_range(a..b, &ins.text);
                let (s, e) = (a + ins.select.start, a + ins.select.end);
                state.cursor.set_char_range(Some(CCursorRange::two(
                    CCursor::new(doc::byte_to_char(&buf, s)),
                    CCursor::new(doc::byte_to_char(&buf, e)),
                )));
                state.store(&ctx, id);
                line_step = Some(format!("completed {name}"));
            }
        }
        // egui drops a text field's focus on Esc before the frame starts, so
        // an Esc with nothing focused is the editor's too, unless it closes
        // a colour picker.
        let esc = ctx.input(|i| i.key_pressed(Key::Escape))
            && (focused_before || ctx.memory(|m| m.focused().is_none()))
            && !self
                .code_picker
                .is_some_and(|(h, _, _)| h == SwatchHost::Node);
        // The Enter that pressed a focused menu entry (#58) is still in the
        // input on the frame the editor opens: it neither closes the editor
        // nor types a newline.
        if ne.fresh {
            ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        }
        let enter = ne.kind.one_line()
            && focused_before
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
        // Vim's `a A I o O` and the line clipboard, on the text shown (#44).
        if focused_before && line_step.is_none() {
            let mut state = egui::text_edit::TextEditState::load(&ctx, id).unwrap_or_default();
            let sel = state.cursor.char_range().map_or((0, 0), |r| {
                (
                    doc::char_to_byte(&buf, r.primary.index.into()),
                    doc::char_to_byte(&buf, r.secondary.index.into()),
                )
            });
            if let Some((new, at, step)) = self.line_keys(&ctx, &shown, sel) {
                let ch = CCursor::new(doc::byte_to_char(&new, at));
                state.cursor.set_char_range(Some(CCursorRange::one(ch)));
                state.store(&ctx, id);
                buf = new;
                line_step = step.map(String::from);
            }
        }
        let caret_before = egui::text_edit::TextEditState::load(&ctx, id)
            .and_then(|s| s.cursor.char_range())
            .map(|r| r.primary.index);

        // Geometry: wide enough for the code and its inline diagnostics,
        // inside the canvas, never over the node and its ports (#43).
        let ch = theme::char_width(ui);
        // Each line's width in characters, with the room its colour
        // swatches take (#50).
        let swatch_cols = swatch_space(ui) / ch;
        let cols: Vec<f32> = shown
            .lines()
            .map(|l| {
                l.chars().count() as f32 + widgets::color_literals(l).len() as f32 * swatch_cols
            })
            .collect();
        let longest = cols.iter().copied().fold(0.0, f32::max);
        let note = diags
            .iter()
            .map(|d| d.2.chars().count() + 5)
            .max()
            .unwrap_or(0);
        let max_w = (clip.width() - 24.0).max(ch * 20.0);
        let width = ((longest + note as f32 + 2.0) * ch)
            .max(ch * 48.0)
            .max(ne.anchor.width())
            .min(max_w);
        // Lines too long for the panel wrap, so it never grows past the
        // canvas into the panes beside it.
        let per_row = (width / ch - 1.0).max(1.0);
        let rows: usize = cols
            .iter()
            .map(|c| (c / per_row).ceil().max(1.0) as usize)
            .sum::<usize>()
            .max(1)
            + usize::from(shown.ends_with('\n'));
        let row_h = theme::row_height(ui);
        let height = (rows as f32 + 2.0) * (row_h + 2.0) + 16.0;
        let size = vec2(width + 12.0, height);
        let pos = if ne.anchor.is_positive() {
            nodecode::panel_pos(ne.anchor, size, clip)
        } else {
            let c = clip.center() - vec2(size.x / 2.0, 0.0);
            c.clamp(clip.min, (clip.max - size).max(clip.min))
        };
        let title = format!("{} · {}", ne.key.name, ne.kind.label());
        let hint = if ne.paused {
            "NORMAL · i edits"
        } else if ne.kind.one_line() {
            "Enter / Esc to close"
        } else {
            "Esc to close"
        };
        let n_diag = diags.len();
        // Drawn in the canvas's layer, over the nodes: the panel takes the
        // pointer there, so the canvas never pans or zooms under it.
        let panel = Rect::from_min_size(pos, size);
        ui.interact(
            panel,
            Id::unique("isoline-node-code-panel"),
            Sense::click_and_drag(),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(panel));
        child.set_clip_rect(clip);
        let out = egui::Frame::NONE
            .fill(theme::PANEL)
            .stroke(Stroke::new(1.0, ACCENT))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(theme::margin(theme::PAD_POPUP))
            .show(&mut child, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.colored_label(ACCENT, &title);
                    if n_diag > 0 {
                        ui.colored_label(ERROR, format!("· {n_diag} diagnostic(s)"));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.colored_label(DIM, hint);
                    });
                });
                ui.colored_label(BORDER, "─".repeat((width / ch) as usize));
                let mut layouter = |ui: &Ui, b: &dyn egui::TextBuffer, w: f32| {
                    let text = b.as_str();
                    let cursor = edit_cursor(ui, id, text);
                    let mut job = code_layout(text, &diags, swatch_space(ui), cursor);
                    job.wrap.max_width = w;
                    ui.ctx().fonts_mut(|f| f.layout_job(job))
                };
                let out = egui::TextEdit::multiline(&mut buf)
                    .id(id)
                    .code_editor()
                    .frame(egui::Frame::NONE)
                    .desired_width(f32::INFINITY)
                    .desired_rows(rows)
                    .event_filter(complete::filter(self.complete.is_open(id)))
                    .layouter(&mut layouter)
                    .show(ui);
                paint_diags(ui, &out, &buf, &diags);
                out
            })
            .inner;
        // Colour swatches on the node's code (#50): a pick edits the buffer
        // like typing would, but as its own undo step.
        let title = format!("{} · ", ne.key.name);
        let (file, reg) = (self.doc.text.clone(), region.clone());
        let to_file = |b: usize| nodecode::to_file(&file, &reg, b);
        let (pick, picker) = self.text_swatches(ui, &out, &buf, SwatchHost::Node, &title, &to_file);
        if picker.is_none() {
            self.code_hover(ui, &out, &buf, &to_file);
        }
        let mut picked = None;
        if let Some((span, new)) = pick
            && let Ok(b) = widgets::set_span(&buf, span, &new)
        {
            let (ln, col) = doc::line_col(&file, to_file(span.start as usize));
            picked = Some((format!("set {} colour {ln}:{col}", ne.key.name), new));
            buf = b;
        }
        let focused = out.response.response.has_focus();
        ne.fresh = false;
        if focused {
            self.insert = true;
        }
        if let Some((label, new)) = picked {
            let (text, r2) = nodecode::write(&self.doc.text, &region, &buf);
            let down = ctx.input(|i| i.pointer.any_down());
            let before = self.snapshot();
            self.literal_run
                .edit(&mut self.history, before, label.clone(), down);
            self.doc.text = text;
            self.pending = Some(Instant::now());
            ne.region = r2;
            ne.seen = self.doc.text.clone();
            self.message = Some((format!("{label} = {new} · u to undo"), OK));
        } else if buf != shown {
            let (new, r2) = nodecode::write(&self.doc.text, &region, &buf);
            let cursor = out.cursor_range.map_or(r2.end, |c| {
                let b = doc::char_to_byte(&buf, c.primary.index.into());
                nodecode::to_file(&new, &r2, b)
            });
            let now = Instant::now();
            let before = self.snapshot();
            match line_step {
                Some(label) => self.history.record(before, Some(label)),
                None => self.history.typed(before, &new, cursor, now),
            }
            self.doc.text = new;
            self.pending = Some(now);
            ne.region = r2;
            ne.seen = self.doc.text.clone();
        }
        if let Some(c) = out.cursor_range {
            let (text, r) = (&self.doc.text, &ne.region);
            let file =
                |cc: CCursor| nodecode::to_file(text, r, doc::char_to_byte(&buf, cc.index.into()));
            let sel = (file(c.primary), file(c.secondary));
            self.cursor = sel.0;
            if ne.mirrored != Some(sel) {
                ne.mirrored = Some(sel);
                self.mirror = Some(sel);
            }
        }
        if focused {
            let edit = (
                buf != shown,
                buf.len() < shown.len(),
                out.cursor_range.map(|r| r.primary.index) != caret_before,
            );
            let (file, reg) = (self.doc.text.clone(), ne.region.clone());
            self.complete_after(ui, id, &out, edit, &buf, |b| {
                nodecode::to_file(&file, &reg, b)
            });
        } else if self.complete.is_open(id) {
            self.complete.close();
        }
        // Close only on Esc, Enter (one-line), a click outside the panel or
        // another text field taking the keyboard; losing the window's focus
        // keeps it open (#43).
        let pressed_outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .press_origin()
                    .is_some_and(|p| !panel.contains(p) && !picker.is_some_and(|r| r.contains(p)))
        });
        // The colour picker's own fields may take the keyboard.
        let other_focused = ctx.memory(|m| m.focused().is_some_and(|f| f != id))
            && !colorpick::has_keyboard(&ctx)
            && picker.is_none();
        let frame = nodecode::Frame {
            esc,
            enter,
            pressed_outside,
            other_focused,
            settling,
        };
        let paused = ne.paused;
        self.node_edit = Some(ne);
        if frame.after() == nodecode::After::Close {
            self.close_node_edit(&ctx);
        } else if !focused && !settling && !paused && ctx.input(|i| i.focused) {
            // Nothing else has the keyboard: egui dropped it when the OS
            // window lost focus (alt-tab). Take it back now the window is
            // focused again.
            ctx.memory_mut(|m| m.request_focus(id));
        }
    }

    /// Insert a node chosen in the add-node palette (#13): one undoable edit,
    /// labelled "added fbm_1". The cursor moves to the new statement.
    fn add_node(&mut self, a: canvas::AddNode) {
        self.flush();
        if self.graph.stale || self.graph.recovered {
            self.message = Some(("fix the parse error to add nodes".into(), WARNING));
            return;
        }
        let nodes = &self.graph.nodes;
        let from = a.from.and_then(|(i, k)| {
            Some(palette::From {
                src: ports::source(nodes, i, k),
                ty: nodes.get(i)?.outputs.get(k)?.ty,
            })
        });
        let file = &self.doc.compiled.file;
        if let Some(q) = &a.expr {
            let r = quick::insert(&self.doc.text, file, q, a.at, from.as_ref());
            return self.add_quick(r, from, &a.share);
        }
        let param = matches!(a.entry, palette::Entry::Param(_));
        match palette::insert(&self.doc.text, file, a.entry, a.at, from.as_ref()) {
            Ok(r) => {
                let label = format!("added {}", r.name);
                let note = from
                    .map(|f| format!(" ← {}", f.src.text()))
                    .unwrap_or_default();
                // Its own `uv` node, just left of it (#94), or the one it
                // was wired from (#169).
                let text = instances::with_own(&r.text, &r.name);
                let text = shared(text, &r.name, &a.share);
                self.replace_text_labeled(text, Some(label.clone()));
                if let Some(i) = self
                    .doc
                    .compiled
                    .file
                    .stmts
                    .iter()
                    .position(|s| s.name.name == r.name && s.kind != StmtKind::Out)
                {
                    self.select_stmt(i);
                }
                // A new param is named on the spot (#47).
                if param
                    && let Some(n) = self
                        .graph
                        .nodes
                        .iter()
                        .find(|n| n.name == r.name && n.kind == Some(StmtKind::Param))
                {
                    self.canvas.start_rename(n);
                }
                self.message = Some(match &r.warning {
                    // A wire that only fits by converting (#142).
                    Some(w) => (format!("{label}{note} · {w}"), WARNING),
                    None => (format!("{label}{note} · u to undo"), OK),
                });
                // An expression preset opens in the node editor, to write
                // its expression (#85).
                if matches!(a.entry, palette::Entry::Expr(_))
                    && let Some(i) = self
                        .graph
                        .nodes
                        .iter()
                        .position(|n| n.name == r.name && n.kind == Some(StmtKind::Let))
                {
                    self.open_node_edit(i, Expand::Code);
                }
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Apply a quick expression inserted from the palette (#87): one undoable
    /// edit, labelled "added expr". Without a source, the node editor opens
    /// with the first placeholder selected.
    fn add_quick(
        &mut self,
        r: Result<quick::Quick, String>,
        from: Option<palette::From>,
        share: &Option<(String, (i64, i64))>,
    ) {
        let r = match r {
            Ok(r) => r,
            Err(e) => {
                self.message = Some((format!("can't add the expression: {e}"), WARNING));
                return;
            }
        };
        let label = format!("added {}", r.name);
        let note = from
            .map(|f| format!(" ← {}", f.src.text()))
            .unwrap_or_default();
        // Its own `uv` node, just left of it (#94): the attribute goes above
        // the statement, so the placeholder moves by what it adds.
        let text = shared(instances::with_own(&r.text, &r.name), &r.name, share);
        let grew = text.len() - r.text.len();
        let select = r.select.map(|s| s.start + grew..s.end + grew);
        self.replace_text_labeled(text, Some(label.clone()));
        if let Some(i) = self
            .doc
            .compiled
            .file
            .stmts
            .iter()
            .position(|s| s.name.name == r.name && s.kind == StmtKind::Let)
        {
            self.select_stmt(i);
        }
        self.message = Some((format!("{label}{note} · u to undo"), OK));
        if let Some(sel) = select
            && let Some(i) = self
                .graph
                .nodes
                .iter()
                .position(|n| n.name == r.name && n.kind == Some(StmtKind::Let))
        {
            self.cursor = sel.start;
            self.open_node_edit(i, Expand::Code);
            if let Some(ne) = self.node_edit.as_mut() {
                ne.select = Some((sel.start, sel.end));
            }
        }
    }

    /// A node operation from the canvas (#16, #17): one undoable edit with a
    /// label such as "promoted height to a block".
    fn node_op(&mut self, op: canvas::NodeOp) {
        self.flush();
        if self.graph.stale || !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error first".into(), WARNING));
            return;
        }
        let text = &self.doc.text;
        let compiled = &self.doc.compiled;
        let name = |s: usize| match graph::item(&compiled.file, s) {
            Some(graph::Item::Stmt(s)) => s.name.name.clone(),
            Some(graph::Item::Error(e)) => graph::broken_name(e),
            None => String::new(),
        };
        // An error node (#49) can be moved, deleted and edited, nothing else.
        let broken = |s: usize| s >= compiled.file.stmts.len();
        let refused = match &op {
            canvas::NodeOp::Delete(_) | canvas::NodeOp::Paste { .. } => false,
            canvas::NodeOp::Duplicate(items)
            | canvas::NodeOp::Copy(items)
            | canvas::NodeOp::Cut { items, .. } => items.iter().any(|&(s, _)| broken(s)),
            canvas::NodeOp::Promote(s)
            | canvas::NodeOp::Inline(s)
            | canvas::NodeOp::Materialise(s)
            | canvas::NodeOp::MakePlain(s)
            | canvas::NodeOp::Rename { stmt: s, .. }
            | canvas::NodeOp::Collapse { stmt: s, .. }
            | canvas::NodeOp::Export { stmt: s, .. }
            | canvas::NodeOp::Size { stmt: s, .. } => broken(*s),
        };
        if refused {
            self.message = Some((
                "a broken statement can only be moved, deleted or edited".into(),
                WARNING,
            ));
            return;
        }
        let mut select_after: Option<Vec<canvas::NodeKey>> = None;
        let what = |n: usize, one: String| match n {
            1 => one,
            n => format!("{n} nodes"),
        };
        let result: Result<(String, String, String), String> = match op {
            // As isoline text on the clipboard (#105); the file is unchanged.
            canvas::NodeOp::Copy(items) => {
                match clip::serialise(text, &compiled.file, &items) {
                    Some(t) => {
                        let label = format!("copied {}", what(items.len(), name(items[0].0)));
                        self.clipboard_out = Some(t);
                        self.message = Some((label, OK));
                    }
                    None => self.message = Some(("nothing to copy".into(), WARNING)),
                }
                return;
            }
            // Copy, then delete: `uv` nodes by #108's rules first (the
            // statements stay put), then the items by #17's.
            canvas::NodeOp::Cut { items, implicit } => {
                let copied = clip::serialise(text, &compiled.file, &items);
                let stmts: Vec<usize> = items.iter().map(|i| i.0).collect();
                let implicit: Vec<(usize, String)> = implicit
                    .into_iter()
                    .filter(|(s, _)| !stmts.contains(s))
                    .collect();
                let label = match (items.first(), implicit.len()) {
                    (Some(&(s, _)), _) => format!("cut {}", what(items.len(), name(s))),
                    (None, n) => format!("cut {n} input nodes"),
                };
                let replaced = &self.replaced;
                let recorded = |b: &str, i: &str| -> Option<String> {
                    replaced.get(&(b.to_string(), i.to_string())).cloned()
                };
                let after = instances::delete(text, &implicit).and_then(|t| {
                    if stmts.is_empty() {
                        return Ok(t);
                    }
                    let c = doc::compile_at(&t, 16);
                    refactor::delete(&t, &c, &stmts, &recorded).map(|d| d.text)
                });
                if after.is_ok()
                    && let Some(c) = copied
                {
                    self.clipboard_out = Some(c);
                }
                after.map(|t| (t, label, String::new()))
            }
            // Clipboard text at the cursor (#105): the pasted nodes become
            // the selection.
            canvas::NodeOp::Paste { text: clip, at } => {
                clip::paste(text, &clip, (at.0 as f32, at.1 as f32)).map(|p| {
                    let label = match p.nodes.as_slice() {
                        [(one, _)] => format!("pasted {one}"),
                        many => format!("pasted {} nodes", many.len()),
                    };
                    let note = match p.unwired.as_slice() {
                        [] => String::new(),
                        [one] => format!(" \u{b7} 1 input unwired: {one}"),
                        many => {
                            format!(" \u{b7} {} inputs unwired: {}", many.len(), many.join(", "))
                        }
                    };
                    select_after = Some(
                        p.nodes
                            .iter()
                            .map(|(n, k)| canvas::NodeKey {
                                name: n.clone(),
                                kind: k.keyword(),
                            })
                            .collect(),
                    );
                    (p.text, label, note)
                })
            }
            canvas::NodeOp::Promote(s) => refactor::promote(text, compiled, s)
                .map(|t| (t, format!("promoted {} to a block", name(s)), String::new())),
            canvas::NodeOp::Inline(s) => refactor::inline(text, compiled, s)
                .map(|t| (t, format!("inlined {}", name(s)), String::new())),
            // One text edit, one undo step; the IR changes (#79).
            canvas::NodeOp::Materialise(s) => isoline_edit::passes::materialise(text, compiled, s)
                .map(|t| {
                    (
                        t,
                        format!("materialised {} as a pass", name(s)),
                        String::new(),
                    )
                }),
            canvas::NodeOp::MakePlain(s) => isoline_edit::passes::make_plain(text, compiled, s)
                .map(|t| (t, format!("made {} a plain let", name(s)), String::new())),
            canvas::NodeOp::Rename { stmt, to } => {
                refactor::rename(text, compiled, stmt, &to).map(|t| {
                    (
                        t,
                        format!("renamed {} \u{2192} {to}", name(stmt)),
                        String::new(),
                    )
                })
            }
            canvas::NodeOp::Duplicate(items) => {
                let mut items: Vec<_> = items.into_iter().map(|(s, at)| (s, Some(at))).collect();
                let mut seen = std::collections::HashSet::new();
                items.retain(|(s, _)| seen.insert(*s));
                let selected = self.canvas.selected().cloned().collect();
                let shares = instances::copy_shares(&self.graph, &compiled.file, &items, &selected);
                refactor::duplicate(text, &compiled.file, &items).map(|mut d| {
                    // A copy reads the `uv` node its original does, unless
                    // that node was duplicated too (#169).
                    for (k, value, at) in &shares {
                        d.text = instances::share(&d.text, &d.names[*k], value, *at);
                    }
                    let (label, note) = match items.as_slice() {
                        [(s, _)] => (
                            format!("duplicated {}", name(*s)),
                            format!(" as {}", d.names.join(", ")),
                        ),
                        many => (format!("duplicated {} nodes", many.len()), String::new()),
                    };
                    (d.text, label, note)
                })
            }
            canvas::NodeOp::Delete(stmts) => {
                let replaced = &self.replaced;
                let recorded = |b: &str, i: &str| -> Option<String> {
                    replaced.get(&(b.to_string(), i.to_string())).cloned()
                };
                refactor::delete(text, compiled, &stmts, &recorded).map(|d| {
                    let label = match d.names.as_slice() {
                        [one] => format!("deleted {one}"),
                        many => format!("deleted {} nodes", many.len()),
                    };
                    let note = if d.reset.is_empty() {
                        String::new()
                    } else {
                        format!(" \u{b7} reset {}", d.reset.join(", "))
                    };
                    (d.text, label, note)
                })
            }
            canvas::NodeOp::Collapse { stmt, on } => {
                let t = placement::set_flag(text, &compiled.file, stmt, "collapsed", on);
                let verb = if on { "collapsed" } else { "expanded" };
                Ok((t, format!("{verb} {}", name(stmt)), String::new()))
            }
            canvas::NodeOp::Export { stmt, on } => {
                let t = placement::set_export(text, &compiled.file, stmt, on);
                let label = if on {
                    format!("exported {}", name(stmt))
                } else {
                    format!("made {} preview-only", name(stmt))
                };
                Ok((t, label, String::new()))
            }
            canvas::NodeOp::Size { stmt, size } => {
                let t = placement::set_size(text, &compiled.file, stmt, size);
                let label = match size {
                    Some((w, h)) => format!("sized {} {w}×{h}", name(stmt)),
                    None => format!("{} follows the bake size", name(stmt)),
                };
                Ok((t, label, String::new()))
            }
        };
        match result {
            Ok((new, label, note)) => {
                self.replace_text_labeled(new, Some(label.clone()));
                self.message = Some((format!("{label}{note} · u to undo"), OK));
                if let Some(keys) = select_after {
                    self.canvas.select_keys(keys);
                }
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Rewrite a literal from its inline widget (#12). One press-drag-release
    /// is one undo step, labelled like "set mask.soft = 0.5".
    fn set_literal(&mut self, c: canvas::LitChange, down: bool) {
        self.flush();
        if self.graph.stale || self.graph.recovered {
            return;
        }
        let Some(n) = self.graph.nodes.get(c.node) else {
            return;
        };
        let file = &self.doc.compiled.file;
        let Some((label, result)) =
            isoline_edit::actions::set_value(&self.doc.text, file, n, c.input, &c.text)
        else {
            return;
        };
        match result {
            Ok(new) if new != self.doc.text => {
                let before = self.snapshot();
                self.literal_run
                    .edit(&mut self.history, before, label.clone(), down);
                self.value_edit(new);
                self.message = Some((format!("{label} · u to undo"), OK));
            }
            Ok(_) => {}
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Put `new` in the buffer for a value widget's edit (a drag frame,
    /// usually): the cursor and the code pane's selection move with the
    /// text around the edit rather than staying at their offsets (#171).
    fn value_edit(&mut self, new: String) {
        let old = std::mem::replace(&mut self.doc.text, new);
        self.cursor = history::map_cursor(&old, &self.doc.text, self.cursor);
        if self.remap.is_none() {
            self.remap = Some(old);
        }
        self.doc.changed();
        self.after_compile();
        // The node editor's cursor follows too, from the mapped one.
        if let Some(ne) = &mut self.node_edit {
            ne.sync_cursor = true;
        }
    }

    /// Set or clear a node's `#[color]` or `#[doc]` from the node menu (#40).
    /// A drag in the colour picker is one undo step, like a slider drag.
    fn set_node_attr(&mut self, a: canvas::AttrChange, down: bool) {
        self.flush();
        if !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error to change nodes".into(), WARNING));
            return;
        }
        let text = &self.doc.text;
        let file = &self.doc.compiled.file;
        let name = |s: usize| file.stmts.get(s).map(|s| s.name.name.clone());
        let (new, label, shown) = match &a {
            canvas::AttrChange::Color { stmt, hex } => {
                let Some(n) = name(*stmt) else { return };
                let new = placement::set_color(text, file, *stmt, hex.as_deref());
                match hex {
                    Some(h) => (new, format!("set colour of {n}"), format!(" = {h}")),
                    None => (new, format!("cleared colour of {n}"), String::new()),
                }
            }
            canvas::AttrChange::Doc { stmt, text: d } => {
                let Some(n) = name(*stmt) else { return };
                let new = placement::set_doc(text, file, *stmt, d);
                let label = if d.trim().is_empty() {
                    format!("removed doc of {n}")
                } else {
                    format!("set doc of {n}")
                };
                (new, label, String::new())
            }
        };
        if new == self.doc.text {
            return;
        }
        if matches!(a, canvas::AttrChange::Color { hex: Some(_), .. }) {
            let before = self.snapshot();
            self.literal_run
                .edit(&mut self.history, before, label.clone(), down);
            self.value_edit(new);
        } else {
            self.replace_text_labeled(new, Some(label.clone()));
        }
        self.message = Some((format!("{label}{shown} · u to undo"), OK));
    }

    /// Add, remove or retarget `#[preview]` on a block: one undoable edit.
    fn set_preview(&mut self, stmt: usize, want: placement::PreviewAttr) {
        self.flush();
        if !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error to change previews".into(), WARNING));
            return;
        }
        let file = &self.doc.compiled.file;
        let Some(name) = file.stmts.get(stmt).map(|s| s.name.name.clone()) else {
            return;
        };
        let new = placement::set_preview(&self.doc.text, file, stmt, &want);
        let label = match want {
            placement::PreviewAttr::Off => format!("hid preview on {name}"),
            placement::PreviewAttr::On(None) => format!("showed preview on {name}"),
            placement::PreviewAttr::On(Some(o)) => format!("showed preview of {name}.{o}"),
        };
        self.replace_text_labeled(new, Some(label.clone()));
        self.message = Some((format!("{label} · u to undo"), OK));
    }

    /// Write moved nodes' positions as `#[pos]` attributes, and moved,
    /// duplicated or deleted `uv` instances (#94): one undoable edit.
    fn place(&mut self, moves: Vec<(NodeKey, i64, i64)>, inst: Vec<instances::Change>) {
        self.flush();
        if !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error to move nodes".into(), WARNING));
            return;
        }
        let file = &self.doc.compiled.file;
        let mut names = Vec::new();
        let moves: Vec<_> = moves
            .into_iter()
            .filter_map(|(k, x, y)| {
                let stmt = canvas::stmt_of(file, &k)?;
                names.push(k.name);
                Some((stmt, x, y))
            })
            .collect();
        let new = placement::set_positions(&self.doc.text, file, &moves);
        let new = instances::apply(&new, &inst);
        let label = match (names.as_slice(), inst.as_slice()) {
            ([], []) => return,
            ([], changes) => instances::label(changes, file),
            ([one], _) => format!("moved {one}"),
            (many, _) => format!("moved {} nodes", many.len()),
        };
        self.replace_text_labeled(new, Some(label.clone()));
        self.message = Some((format!("{label} · u to undo"), OK));
    }

    /// Delete `uv` / `texel` nodes (#108): each is disconnected from its
    /// consumer and its attribute removed, as one undoable edit.
    fn delete_implicit(&mut self, targets: Vec<(usize, String)>) {
        self.flush();
        if !self.canvas.parse_ok() {
            self.message = Some(("fix the parse error to delete nodes".into(), WARNING));
            return;
        }
        let file = &self.doc.compiled.file;
        let label = match targets.as_slice() {
            [(s, name)] => format!(
                "deleted {}'s {name} node",
                file.stmts.get(*s).map_or("?", |s| s.name.name.as_str())
            ),
            many => format!("deleted {} input nodes", many.len()),
        };
        match instances::delete(&self.doc.text, &targets) {
            Ok(new) => {
                self.replace_text_labeled(new, Some(label.clone()));
                self.message = Some((format!("{label} · u to undo"), OK));
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Apply a graph wiring edit as a text edit (undo with `u`). With
    /// `adopt`, the wired `uv` / `texel` node becomes the consumer's own
    /// instance in the same edit (#97).
    fn wire(&mut self, w: Wire, adopt: Option<canvas::Adopt>) {
        self.flush();
        if self.graph.stale || self.graph.recovered {
            self.message = Some(("fix the parse error to wire nodes".into(), WARNING));
            return;
        }
        let result = isoline_edit::actions::wire(
            &self.doc.text,
            &self.doc.compiled,
            &self.graph,
            w,
            &self.replaced,
        );
        match result {
            Ok(isoline_edit::actions::Wired {
                done:
                    isoline_edit::actions::Done {
                        text: new,
                        label,
                        note,
                    },
                record,
            }) => {
                if let Some((key, lit)) = record {
                    self.replaced.insert(key, lit);
                }
                let new = match &adopt {
                    Some(a) => instances::apply(&new, std::slice::from_ref(&a.change)),
                    None => new,
                };
                if let Some(id) = adopt.and_then(|a| a.transient) {
                    self.canvas.remove_transient(id);
                }
                self.replace_text_labeled(new, Some(label.clone()));
                self.graph.set_transients(self.canvas.transients());
                self.message = Some((format!("{label}{note} · u to undo"), OK));
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Replace the whole buffer as one undoable edit, with a label shown on
    /// undo / redo such as "connected a → b" or "moved mask".
    fn replace_text_labeled(&mut self, text: String, label: Option<String>) {
        if text == self.doc.text {
            return;
        }
        let before = self.snapshot();
        self.history.record(before, label);
        self.doc.text = text;
        self.cursor = history::clamp_cursor(&self.doc.text, self.cursor);
        self.doc.changed();
        self.after_compile();
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            text: self.doc.text.clone(),
            cursor: self.cursor,
        }
    }

    /// Put back a state from the history, cursor included.
    fn restore(&mut self, state: Snapshot) {
        self.doc.text = state.text;
        self.cursor = history::clamp_cursor(&self.doc.text, state.cursor);
        self.jump = Some(doc::byte_to_char(&self.doc.text, self.cursor));
        self.slider_run = None;
        self.literal_run.end();
        if let Some(ne) = &mut self.node_edit {
            ne.sync_cursor = true;
        }
        self.doc.changed();
        self.after_compile();
    }

    fn undo(&mut self) {
        self.flush();
        let current = self.snapshot();
        self.message = Some(match self.history.undo(current) {
            Some(r) => {
                self.restore(r.state);
                let what = with_label("undone", r.label);
                self.agent.expect_user(&self.doc.text, what.clone());
                (what, DIM)
            }
            None => ("nothing to undo".into(), DIM),
        });
    }

    fn redo(&mut self) {
        self.flush();
        let current = self.snapshot();
        self.message = Some(match self.history.redo(current) {
            Some(r) => {
                self.restore(r.state);
                let what = with_label("redone", r.label);
                self.agent.expect_user(&self.doc.text, what.clone());
                (what, DIM)
            }
            None => ("nothing to redo".into(), DIM),
        });
    }

    /// "compiling… 2.4 s" while the newest edit waits for its GPU
    /// pipelines (#138).
    fn compiling_text(&self) -> Option<String> {
        let c = self.compiling?;
        Some(format!(
            "compiling… {:.1} s",
            c.since.elapsed().as_secs_f64()
        ))
    }

    fn preview_pane(&mut self, ui: &mut Ui) {
        // A horizontal row is at least a control tall (`interact_size`).
        // The output tabs take as many rows as they need (#152, #215).
        let avail = ui.available_rect_before_wrap();
        let tabs = self.output_tabs();
        let row = theme::row_height(ui).max(theme::ROW_H);
        let ch = theme::char_width(ui);
        let gap = ui.spacing().item_spacing.x;
        let widths: Vec<f32> = tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let label = format!("[{}]{}", i + 1, t.name).chars().count() as f32 * ch;
                let size = t.size.as_ref().map_or(0.0, |s| {
                    gap + s.chars().count() as f32 * ch * (theme::FONT_SIZE - 2.0)
                        / theme::FONT_SIZE
                });
                TAB_EYE_W + gap + label + size + gap + theme::GAP_S
            })
            .collect();
        let tabs_h = tab_rows(&widths, avail.width()) as f32 * row + theme::GAP_S;
        let (square, img) = preview_rects(avail, tabs_h, self.doc.size);
        let p = ui.painter_at(avail);
        p.rect_filled(img, CornerRadius::ZERO, theme::PANEL);
        if self.no_outputs() {
            // Not "baking…" forever (#141): say what to add, as `check`
            // does (W0003).
            p.text(
                img.center(),
                egui::Align2::CENTER_CENTER,
                NO_OUTPUTS,
                theme::mono(),
                DIM,
            );
        } else if let Some(t) = &self.texture {
            let n = self.tile as f32;
            p.image(
                t.id(),
                img,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(n, n)),
                Color32::WHITE,
            );
        } else {
            p.text(
                img.center(),
                egui::Align2::CENTER_CENTER,
                self.compiling_text().unwrap_or_else(|| "baking…".into()),
                theme::mono(),
                DIM,
            );
        }
        let stale = self.doc.compiled.has_errors()
            || self
                .last
                .as_ref()
                .is_some_and(|l| l.generation != self.doc.generation);
        if stale && self.texture.is_some() && !self.no_outputs() {
            let msg = if self.doc.compiled.has_errors() {
                "errors · showing last good bake".to_string()
            } else if let Some(c) = self.compiling_text() {
                c
            } else {
                "baking…".to_string()
            };
            // A badge in the image's corner: button padding around the
            // text, inset by a small gap (#156).
            let g = p.layout_no_wrap(msg, theme::mono(), BG);
            let r = Rect::from_min_size(
                img.left_top() + vec2(theme::GAP_S, theme::GAP_S),
                g.size() + theme::PAD_BUTTON * 2.0,
            );
            p.rect_filled(
                r,
                CornerRadius::ZERO,
                if self.doc.compiled.has_errors() {
                    ERROR
                } else {
                    DIM
                },
            );
            p.galley(r.min + theme::PAD_BUTTON, g, BG);
        }
        // Output tabs: [1]height [2]normal …, each with its export eye
        // and size (#152, #215); a preview-only output is dimmed.
        let mut toggle: Option<canvas::NodeOp> = None;
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                pos2(avail.left(), square.bottom() + theme::GAP_S),
                vec2(avail.width(), tabs_h - theme::GAP_S),
            )),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, t) in tabs.iter().enumerate() {
                        // Each tab wraps as one piece, its eye with its name.
                        if i > 0 && ui.available_width() < widths[i] {
                            ui.end_row();
                        }
                        let here = i == self.output;
                        let color = match (here, t.export) {
                            (true, true) => ACCENT,
                            (true, false) => ACCENT.gamma_multiply(0.55),
                            (false, true) => DIM,
                            (false, false) => DIM.gamma_multiply(0.5),
                        };
                        let (eye, resp) =
                            ui.allocate_exact_size(vec2(TAB_EYE_W, 10.0), Sense::click());
                        canvas::draw_eye(ui.painter(), eye, t.export, resp.hovered(), 1.0);
                        let resp = resp.on_hover_text(if t.export {
                            "exported by build, F5 and Export · click: preview-only"
                        } else {
                            "preview-only: build, F5 and Export skip it · click: export"
                        });
                        if resp.clicked()
                            && let Some(stmt) = t.stmt
                        {
                            toggle = Some(canvas::NodeOp::Export {
                                stmt,
                                on: !t.export,
                            });
                        }
                        let text =
                            egui::RichText::new(format!("[{}]{}", i + 1, t.name)).color(color);
                        let label = ui.add(egui::Label::new(text).sense(Sense::click()));
                        let label = match &t.size {
                            Some(size) => label.on_hover_text(format!("export size: {size}")),
                            None => label,
                        };
                        if label.clicked() {
                            self.set_output(i);
                        }
                        if let Some(size) = &t.size {
                            ui.label(
                                egui::RichText::new(size)
                                    .color(DIM.gamma_multiply(0.8))
                                    .size(theme::FONT_SIZE - 2.0),
                            );
                        }
                        ui.add_space(theme::GAP_S);
                    }
                });
            },
        );
        if let Some(op) = toggle {
            self.node_op(op);
        }
    }

    /// [`App::output_tabs`] for the session's `state` (#152, #215).
    pub(crate) fn output_tabs_json(&self) -> serde_json::Value {
        let file = &self.doc.compiled.file;
        let own = isoline_lang::outputs::out_settings(file);
        self.output_tabs()
            .iter()
            .map(|t| {
                let size = own.iter().find(|o| o.name == t.name).and_then(|o| o.size);
                serde_json::json!({
                    "output": t.name,
                    "export": t.export,
                    "size": size.map(|(w, h)| [w, h]),
                })
            })
            .collect()
    }

    /// Each output as its preview tab shows it (#152, #215).
    fn output_tabs(&self) -> Vec<OutputTab> {
        let file = &self.doc.compiled.file;
        self.output_names()
            .into_iter()
            .map(|(name, _)| {
                let at = file.stmts.iter().position(|s| {
                    s.kind == isoline_lang::ast::StmtKind::Out && s.name.name == name
                });
                let o = at.map(|k| isoline_lang::outputs::of_stmt(&file.stmts[k]));
                OutputTab {
                    export: o.as_ref().is_none_or(|o| o.export),
                    size: o.as_ref().map(canvas::size_readout),
                    // Not while the text does not parse: the statements
                    // may not be the outputs shown.
                    stmt: at.filter(|_| !self.doc.compiled.outputs.is_empty()),
                    name,
                }
            })
            .collect()
    }

    fn params_pane(&mut self, ui: &mut Ui) {
        if self.doc.compiled.params.is_empty() {
            if self.good_params.is_empty() || !self.doc.compiled.has_errors() {
                ui.colored_label(DIM, "no params (declare one: param k = 0.5 in 0.0..1.0)");
            } else {
                ui.colored_label(DIM, "fix the parse error to edit params");
                for p in &self.good_params {
                    ui.colored_label(DIM, format!(" {}  {}", p.name, doc::format_param_value(p)));
                }
            }
            return;
        }
        let name_w = self
            .doc
            .compiled
            .params
            .iter()
            .map(|p| p.name.chars().count())
            .max()
            .unwrap_or(0);
        let ranges: Vec<(f64, f64)> = (0..self.doc.compiled.params.len())
            .map(|i| self.range_of(i))
            .collect();
        let colors: Vec<Option<([u8; 4], bool)>> = (0..self.doc.compiled.params.len())
            .map(|i| {
                let p = &self.doc.compiled.params[i];
                let rgba = self.doc.param_rgba(i)?;
                let text = self.doc.text.get(p.value_span.range()).unwrap_or("");
                let alpha = widgets::Hex::parse(text).is_some_and(|h| h.alpha());
                Some((rgba, alpha))
            })
            .collect();
        let mut change: Option<(usize, usize, f64)> = None;
        let mut pick: Option<(usize, [u8; 4])> = None;
        let mut picker_at: Option<(usize, [u8; 4], bool, egui::Pos2)> = None;
        let mut select = None;
        let mut typing = self.param_typing.take();
        egui::ScrollArea::vertical()
            .id_salt("params-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, p) in self.doc.compiled.params.iter().enumerate() {
                    let comps = if p.ty == Type::Color {
                        1
                    } else {
                        p.value.len()
                    };
                    for k in 0..comps {
                        ui.horizontal(|ui| {
                            let sel = i == self.param && k == self.param_comp;
                            let name = if k == 0 { p.name.as_str() } else { "" };
                            let head = format!("{}{name:<name_w$}", if sel { "▸" } else { " " });
                            let label = ui.add(
                                egui::Label::new(egui::RichText::new(head).color(if sel {
                                    ACCENT
                                } else {
                                    TEXT
                                }))
                                .sense(Sense::click()),
                            );
                            if label.clicked() {
                                select = Some((i, k));
                            }
                            if let Some(note) = doc::structural_note(p) {
                                label.on_hover_text(note);
                            }
                            if let Some((rgba, alpha)) = colors[i] {
                                // A colour: its literal, and a swatch that opens the picker.
                                let text = self.doc.text.get(p.value_span.range()).unwrap_or("");
                                let like = widgets::Lit::Color(
                                    widgets::Hex::parse(text).unwrap_or_default(),
                                );
                                if let Some(typed) = param_value(
                                    ui,
                                    &mut typing,
                                    (i, 0),
                                    &format!("{text:>10}"),
                                    text,
                                    like,
                                ) && let Some(h) = widgets::Hex::parse(&typed)
                                {
                                    pick = Some((i, h.rgba));
                                }
                                let h = theme::row_height(ui);
                                let (r, resp) =
                                    ui.allocate_exact_size(vec2(h * 1.6, h), Sense::click());
                                let open = self.param_picker.is_some_and(|(j, _)| j == i);
                                let stroke = if open || resp.hovered() {
                                    Stroke::new(1.5, ACCENT)
                                } else {
                                    Stroke::new(1.0, theme::BORDER)
                                };
                                ui.painter().rect(
                                    r.shrink(1.0),
                                    CornerRadius::same(2),
                                    canvas::rgba_color(rgba),
                                    stroke,
                                    egui::StrokeKind::Inside,
                                );
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    select = Some((i, 0));
                                    self.param_picker = (!open).then_some((i, true));
                                }
                                if self.param_picker.is_some_and(|(j, _)| j == i) {
                                    picker_at = Some((i, rgba, alpha, r.left_bottom()));
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| ui.colored_label(DIM, "color"),
                                );
                                return;
                            }
                            let v0 = p.value.get(k).copied().unwrap_or(0.0);
                            let shown = doc::format_param(v0, p.ty);
                            let comp = match (p.value.len(), k) {
                                (1, _) => String::new(),
                                (_, k) => format!("{} ", ["x", "y", "z", "w"][k.min(3)]),
                            };
                            ui.colored_label(TEXT, format!("{comp:>2}"));
                            let like = if p.ty == Type::Int {
                                widgets::Lit::Int(v0.round() as i64)
                            } else {
                                widgets::Lit::Float(v0)
                            };
                            if let Some(typed) = param_value(
                                ui,
                                &mut typing,
                                (i, k),
                                &format!("{shown:>8}"),
                                &shown,
                                like,
                            ) && let Some(v) = widgets::value(&typed)
                            {
                                change = Some((i, k, v));
                            }
                            let (lo, hi) = ranges[i];
                            let mut v = v0;
                            let ty = match p.ty {
                                Type::Int => "int",
                                Type::Float => "f32",
                                t => t.name(),
                            };
                            let slider_w =
                                (ui.available_width() - theme::char_width(ui) * 5.0).max(40.0);
                            ui.spacing_mut().slider_width = slider_w;
                            let mut s = egui::Slider::new(&mut v, lo..=hi)
                                .show_value(false)
                                .handle_shape(egui::style::HandleShape::Rect { aspect_ratio: 0.5 });
                            if p.ty == Type::Int {
                                s = s.integer();
                            }
                            let r = ui.add(s);
                            if r.changed() {
                                change = Some((i, k, v));
                            }
                            if r.clicked() || r.drag_started() {
                                select = Some((i, k));
                            }
                            let tag = match (k, doc::structural_note(p)) {
                                (0, Some(_)) => format!("{ty}{}", doc::STRUCTURAL_MARK),
                                (0, None) => ty.to_string(),
                                _ => String::new(),
                            };
                            ui.colored_label(DIM, tag);
                        });
                    }
                }
            });
        // A value whose param is gone takes no more keys.
        let params = &self.doc.compiled.params;
        self.param_typing = typing.filter(|t| {
            params
                .get(t.param)
                .is_some_and(|p| t.comp == 0 || t.comp < p.value.len())
        });
        if let Some((i, k)) = select {
            self.param = i;
            self.param_comp = k;
        }
        // The colour param's picker, under its swatch (#50).
        if let Some((i, mut rgba, alpha, at)) = picker_at {
            let fresh = self
                .param_picker
                .as_mut()
                .is_some_and(|(_, f)| std::mem::take(f));
            let name = self.doc.compiled.params[i].name.clone();
            let pop = colorpick::popup(
                ui.ctx(),
                at + vec2(0.0, 4.0),
                &name,
                &mut rgba,
                alpha,
                &colorpick::palette(&self.doc.text),
                fresh,
            );
            if pop.changed {
                pick = Some((i, rgba));
            }
            if pop.close {
                self.param_picker = None;
            }
        } else {
            self.param_picker = None;
        }
        // One press-drag-release on a slider or in the picker is one undo
        // step, recorded when it first changes the value.
        let pointer_down = ui.ctx().input(|i| i.pointer.any_down());
        let edit = change
            .map(|(i, k, v)| (i, k, Some(v), None))
            .or(pick.map(|(i, c)| (i, 0, None, Some(c))));
        if let Some((i, k, v, c)) = edit {
            self.flush();
            self.param = i;
            self.param_comp = k;
            let before = self.snapshot();
            let name = self.doc.compiled.params[i].name.clone();
            let changed = match (v, c) {
                (Some(v), _) => self.doc.set_param_component(i, k, v),
                (_, Some(c)) => self.doc.set_param_color(i, c),
                _ => false,
            };
            if changed {
                if self.slider_run != Some((i, k)) {
                    self.history.record(before, Some(format!("set {name}")));
                }
                self.slider_run = pointer_down.then_some((i, k));
                self.after_compile();
            }
        }
        if !pointer_down {
            self.slider_run = None;
        }
    }

    fn diagnostics_pane(&mut self, ui: &mut Ui) {
        self.drop_stale_log();
        let c = &self.doc.compiled;
        let mut jump = None;
        egui::ScrollArea::vertical()
            .id_salt("diag-scroll")
            .auto_shrink([false, false])
            .stick_to_bottom(false)
            .show(ui, |ui| {
                if c.diagnostics.is_empty() {
                    let ops = c.program.as_ref().map_or(0, |p| p.ops.len());
                    ui.colored_label(OK, format!("ok · {} outputs · {ops} ops", c.outputs.len()));
                }
                for d in &c.diagnostics {
                    let (color, sev) = match d.severity {
                        Severity::Error => (ERROR, "error"),
                        Severity::Warning => (WARNING, "warning"),
                        _ => (DIM, "note"),
                    };
                    let loc = d.primary.as_ref().map(|l| {
                        let (ln, col) = doc::line_col(&self.doc.text, l.span.start as usize);
                        (format!("{ln}:{col}"), l.span.start as usize)
                    });
                    let text = format!(
                        "{sev}[{}] {} {}",
                        d.code,
                        loc.as_ref().map_or("", |(s, _)| s.as_str()),
                        d.message
                    );
                    let r = ui.add(
                        egui::Label::new(egui::RichText::new(text).color(color))
                            .sense(Sense::click()),
                    );
                    if r.clicked()
                        && let Some((_, at)) = loc
                    {
                        jump = Some(at);
                    }
                }
                if let Some(e) = &self.bake_error {
                    ui.colored_label(ERROR, format!("preview: {e}"));
                }
                if let Some(d) = &self.gpu_device
                    && let Some(l) = bakeinfo::health_line(&d.health)
                {
                    let color = if d.health.is_lost() { ERROR } else { WARNING };
                    ui.colored_label(color, l);
                }
                if !self.log.is_empty() {
                    ui.add_space(theme::GAP_S);
                    for l in &self.log {
                        ui.colored_label(DIM, l);
                    }
                }
            });
        if let Some(at) = jump {
            self.cursor = at;
            self.jump = Some(doc::byte_to_char(&self.doc.text, at));
            self.insert_mode();
        }
    }

    fn status_line(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::PANEL);
        // The bar padding from the window's edges; items clip at the right.
        let inner = rect.shrink2(vec2(theme::PAD_BAR, 0.0));
        let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(inner));
        ui.set_clip_rect(inner);
        ui.horizontal_centered(|ui| {
            if let Overlay::Command(input) = &mut self.overlay {
                ui.colored_label(ACCENT, ":");
                let id = Id::unique("isoline-cmdline");
                // Focused before it runs, so the keys typed with `:` in the
                // same frame reach it (#39).
                ui.memory_mut(|m| m.request_focus(id));
                ui.add(
                    egui::TextEdit::singleline(input)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
                if ui.input(|i| i.key_pressed(Key::Enter)) {
                    let cmd = std::mem::take(input);
                    self.overlay = Overlay::None;
                    self.run_command(ctx, &cmd);
                } else if ui.input(|i| i.key_pressed(Key::Escape)) {
                    self.overlay = Overlay::None;
                }
                return;
            }
            let c = &self.doc.compiled;
            let mode = if self.insert {
                (" INSERT ", OK)
            } else {
                (" NORMAL ", ACCENT)
            };
            let g = ui
                .painter()
                .layout_no_wrap(mode.0.into(), theme::mono(), BG);
            let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::ZERO, mode.1);
            ui.painter().galley(r.min, g, BG);
            let sep = |ui: &mut Ui| {
                ui.colored_label(BORDER, "│");
            };
            ui.colored_label(
                TEXT,
                format!(
                    "{}{}",
                    self.doc.name(),
                    if self.doc.dirty() { " [+]" } else { "" }
                ),
            );
            sep(ui);
            let (errs, warns) = (c.error_count(), c.warning_count());
            if errs > 0 {
                ui.colored_label(ERROR, format!("✗ {errs} err {warns} warn"));
            } else {
                ui.colored_label(
                    if warns > 0 { WARNING } else { OK },
                    format!("✓ 0 err {warns} warn"),
                );
            }
            sep(ui);
            if let Some(c) = self.compiling_text() {
                // A new pipeline compiles in the background (#138); the
                // preview keeps its last image meanwhile.
                ui.colored_label(ACCENT, c).on_hover_text(
                    "a structural edit: the GPU shader compiles in the background; the preview shows the last image until it is done",
                );
                sep(ui);
            }
            if let Some(p) = &self.bake_progress {
                // A long pass chain (#79): where the bake is, and a ✕ to stop
                // it (as :cancel).
                let at = match &p.pass {
                    Some(name) => format!("pass {}/{} · {name}", p.done + 1, p.total),
                    None => format!("{} passes · output", p.total),
                };
                ui.colored_label(ACCENT, at);
                if ui
                    .add(
                        egui::Label::new(egui::RichText::new("✕").color(DIM)).sense(Sense::click()),
                    )
                    .on_hover_text("cancel the preview bake (:cancel); the last image stays")
                    .clicked()
                {
                    self.cancel_bake();
                }
                sep(ui);
            }
            match &self.last {
                Some(l) => {
                    let thumbs = self
                        .thumbs
                        .elapsed
                        .map(|t| format!(" · thumbs {}", fmt_ms(t)))
                        .unwrap_or_default();
                    let passes = pass_counts(l.timing.passes);
                    let device = self
                        .gpu_device
                        .as_ref()
                        .filter(|_| l.backend == PreviewBackend::Gpu);
                    // A software adapter is flagged where the time is.
                    let soft = if device.is_some_and(|d| d.info.software) {
                        " (software)"
                    } else {
                        ""
                    };
                    // A compile-bound bake says so (#137).
                    let compile = bakeinfo::compile_bound(&l.timing);
                    let color = match device.map(|d| &d.health) {
                        Some(h) if h.is_lost() => ERROR,
                        Some(h) if !h.is_ok() => WARNING,
                        _ if self.slow_run.is_some() || !soft.is_empty() || compile.is_some() => {
                            WARNING
                        }
                        _ => TEXT,
                    };
                    let compile = compile
                        .map(|c| format!(" · {}", bakeinfo::compile_note(c)))
                        .unwrap_or_default();
                    ui.colored_label(
                        color,
                        format!(
                            "{}{soft} {}{compile}{passes}{thumbs}",
                            l.backend.name(),
                            fmt_ms(l.timing.elapsed)
                        ),
                    )
                    .on_hover_ui(|ui| {
                        // One part per line; a line never wraps mid-value.
                        ui.add(
                            egui::Label::new(bakeinfo::tooltip(
                                l.backend,
                                l.generation,
                                &l.timing,
                                self.thumbs.elapsed,
                                device,
                            ))
                            .wrap_mode(egui::TextWrapMode::Extend),
                        );
                    })
                }
                None => ui.colored_label(DIM, self.backend.name()),
            };
            sep(ui);
            ui.colored_label(TEXT, crate::commands::size_label(self.doc.size));
            sep(ui);
            ui.colored_label(
                DIM,
                format!("tile {0}×{0} · {1}", self.tile, self.channel.name()),
            );
            sep(ui);
            let (ln, col) = doc::line_col(&self.doc.text, self.cursor);
            ui.colored_label(TEXT, format!("ln {ln}, col {col}"));
            sep(ui);
            self.agent_status(ui);
            sep(ui);
            // Before the message, so a long one cannot push it out of sight.
            if let Some((dir, msg)) = &self.exported
                && self.message.as_ref().is_some_and(|(m, _)| m == msg)
                && ui.small_button("open folder").clicked()
                && let Err(e) = export::open_folder(dir)
            {
                self.message = Some((format!("{}: {e}", dir.display()), ERROR));
            }
            match &self.message {
                Some((m, color)) => ui.colored_label(*color, m),
                None => ui.colored_label(DIM, ":help"),
            };
        });
    }

    /// The File menu bar along the top (#48).
    fn menu_bar(&mut self, ui: &mut Ui) {
        let rect = ui.max_rect();
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::PANEL);
        // The bar padding from the window's edge; the bar's height centres
        // the titles.
        let inner = rect.shrink2(vec2(theme::PAD_BAR, 0.0));
        let ui = &mut ui.new_child(
            egui::UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                widgets::menu_keys(ui);
                ui.set_min_width(MENU_W);
                for op in Op::ALL {
                    if op == Op::Exit {
                        // Every path argument (#99).
                        ui.separator();
                        for m in [Mode::Relative, Mode::Absolute] {
                            let b = egui::Button::new(format!("Make paths {}", m.name()))
                                .shortcut_text(format!(":paths {}", m.name()));
                            if ui.add(b).clicked() {
                                self.paths_all(m);
                            }
                        }
                        ui.separator();
                    }
                    let b = egui::Button::new(op.label()).shortcut_text(op.shortcut());
                    if ui.add(b).clicked() {
                        self.file_op = Some(op);
                    }
                }
            });
        });
    }

    /// Drag handles on the pane borders; a double-click resets one (#48).
    fn pane_borders(&mut self, ui: &mut Ui, r: &layout::Rects) {
        for b in Border::ALL {
            let (Some(grab), Some(line)) = (r.handle(b), r.line(b)) else {
                continue;
            };
            let resp = ui.interact(
                grab,
                Id::unique(("isoline-pane-border", b)),
                Sense::click_and_drag(),
            );
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(if b.vertical() {
                    CursorIcon::ResizeHorizontal
                } else {
                    CursorIcon::ResizeVertical
                });
                ui.painter()
                    .rect_filled(line.expand(1.0), CornerRadius::ZERO, ACCENT);
            }
            if resp.double_clicked() {
                self.layout.reset(b);
            } else if resp.dragged()
                && let Some(p) = resp.interact_pointer_pos()
            {
                self.layout.drag(b, p, r);
            }
        }
    }

    // ---- File → Export… (#64) ---------------------------------------------

    /// Put up the Export dialog: this session's last settings for the graph,
    /// else its manifest target, else the defaults.
    fn open_export(&mut self, ctx: &egui::Context) {
        let outputs = self.output_names();
        if outputs.is_empty() {
            self.message = Some(("nothing to export: the graph has no outputs".into(), ERROR));
            return;
        }
        let graph = self.doc.path.as_deref().map(export::absolute);
        let stem = graph
            .as_deref()
            .map_or_else(|| "untitled".to_string(), export::stem_of);
        // Checkboxes and sizes start from the graph's `#[export]` and
        // `#[size]` (#152, #215).
        let own = isoline_lang::outputs::out_settings(&self.doc.compiled.file);
        let settings = match self.export_memory.get(&graph) {
            Some(s) => {
                let mut s = s.clone();
                s.sync(&stem, &outputs, &own);
                s
            }
            None => {
                let target = graph.as_deref().and_then(|g| {
                    let m = isoline_io::Manifest::load(&export::find_manifest(g)?).ok()?;
                    export::existing_target(&m, g)
                });
                match target {
                    Some(t) => export::Settings::from_target(&stem, &outputs, &own, &t),
                    None => {
                        let backend = match self.backend {
                            PreviewBackend::Cpu => export::BACKENDS[0],
                            PreviewBackend::Gpu => export::BACKENDS[1],
                            PreviewBackend::Auto => export::BACKENDS[2],
                        };
                        export::Settings::fresh(&stem, &outputs, &own, self.doc.size, backend)
                    }
                }
            }
        };
        self.export = Some(export::Dialog::new(settings, stem, graph.as_deref()));
        self.overlay = Overlay::None;
        self.insert = false;
        self.history.end_typing();
        ctx.memory_mut(|m| {
            if let Some(f) = m.focused() {
                m.surrender_focus(f);
            }
        });
    }

    /// The dialog's folder picker, starting in the folder it names.
    fn browse_export_folder(&mut self) {
        let Some(d) = &mut self.export else { return };
        let base = d
            .graph_dir
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let start = match d.settings.folder.trim() {
            "" => base.clone(),
            f => base.join(f),
        };
        let start = if start.is_dir() { start } else { base };
        if let Some(p) = export::pick_folder(&start) {
            d.settings.folder = p.to_string_lossy().into_owned();
        }
    }

    /// Export: check the settings, save a dirty or untitled graph (the CLI
    /// bakes the saved file, as `:bake` does), and run `isoline build` on a
    /// worker thread.
    fn start_export(&mut self) {
        let Some(mut d) = self.export.take() else {
            return;
        };
        if let Err(e) = d.parse_size().and_then(|()| d.settings.check()) {
            d.error = Some(e);
            self.export = Some(d);
            return;
        }
        if self.export_job.is_some() {
            d.error = Some("an export is already running".into());
            self.export = Some(d);
            return;
        }
        if self.doc.dirty() || self.doc.path.is_none() {
            if !self.save_file() {
                d.error = Some("not saved, so not exported (Export bakes the saved file)".into());
                self.export = Some(d);
                return;
            }
            if let Some(p) = &self.doc.path {
                let stem = export::stem_of(p);
                d.settings.restem(&d.stem, &stem);
            }
        }
        let Some(path) = self.doc.path.clone() else {
            return;
        };
        let graph = export::absolute(&path);
        self.export_memory
            .insert(Some(graph.clone()), d.settings.clone());
        let job = export::Job::new(&graph, d.settings);
        let n = job.settings.rows.iter().filter(|r| r.on).count();
        let mut what = format!(
            "exporting {n} output(s) of {} at {}",
            self.doc.name(),
            export::size_text(job.settings.size).replace('x', "×")
        );
        if job.settings.scale != 1.0 {
            what.push_str(&format!(" ×{}", export::scale_text(job.settings.scale)));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(export::run(&job));
        });
        self.export_job = Some((rx, Instant::now(), what));
        self.exported = None;
    }

    /// The running export's progress, then its result.
    fn receive_export(&mut self) {
        let Some((rx, t0, what)) = &self.export_job else {
            return;
        };
        match rx.try_recv() {
            Ok(o) => {
                let summary = o.summary();
                let color = match (&o.code, &o.remembered) {
                    (0, Some(Err(_))) => WARNING,
                    (0, _) => OK,
                    _ => ERROR,
                };
                if o.code == 0 {
                    self.exported = Some((o.out_dir.clone(), summary.clone()));
                }
                self.log.clear();
                self.add_log(o.log());
                self.message = Some((summary, color));
                self.export_job = None;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                self.message = Some((
                    format!("{what} … {:.1} s", t0.elapsed().as_secs_f64()),
                    ACCENT,
                ));
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.message = Some(("export failed: the worker stopped".into(), ERROR));
                self.export_job = None;
            }
        }
    }

    /// The File → Export… dialog (#64).
    fn export_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.export.take() else {
            return;
        };
        // The keys `handle_keys` held back from the panes.
        let input = std::mem::take(&mut d.input);
        if !input.is_empty() {
            ctx.input_mut(|i| i.events.extend(input));
        }
        // The settings follow the fields; an error shows by them.
        let _ = d.parse_size();
        let mut action = d.action.take();
        let mut browse = false;
        let untitled = self.doc.path.is_none();
        let dirty = self.doc.dirty();
        let running = self.export_job.is_some();
        let r = egui::Modal::new(Id::unique("isoline-export"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| {
                let mut text_ids = Vec::new();
                // A fixed width, so the dialog does not shift as its
                // contents change.
                // Narrower in a small window, so it never runs off screen.
                let room = theme::dialog_room(ctx.content_rect().width(), theme::PAD_DIALOG);
                ui.set_width(EXPORT_W.min(room).max(EXPORT_LABEL_W * 4.0));
                theme::dialog_title(ui, "export textures");
                let export::Dialog {
                    settings: s,
                    size: sz,
                    row_sizes,
                    scale,
                    stem,
                    graph_dir,
                    remember_at,
                    overrides,
                    error,
                    ..
                } = &mut d;
                // Labels on one column, values on a second.
                egui::Grid::new("isoline-export-settings")
                    .num_columns(2)
                    .min_col_width(EXPORT_LABEL_W)
                    .spacing([theme::GAP_L, theme::GAP_S])
                    .show(ui, |ui| {
                        ui.colored_label(DIM, "folder");
                        ui.horizontal(|ui| {
                            let hint = graph_dir
                                .as_ref()
                                .map_or("the graph's folder".to_string(), |p| {
                                    p.display().to_string()
                                });
                            let r = ui.add(
                                egui::TextEdit::singleline(&mut s.folder)
                                    .hint_text(hint)
                                    .desired_width(
                                        (ui.available_width() - EXPORT_BROWSE_W).max(120.0),
                                    ),
                            );
                            text_ids.push(r.id);
                            if ui.button("Browse…").clicked() {
                                browse = true;
                            }
                        });
                        ui.end_row();
                        // The size (#148): presets for the longer side,
                        // aspect presets and the lock, then width × height.
                        ui.colored_label(DIM, "size");
                        ui.horizontal(|ui| {
                            for n in export::SIZES {
                                if ui.selectable_label(sz.long() == Some(n), n.to_string()).clicked() {
                                    sz.set_long(n);
                                }
                            }
                        });
                        ui.end_row();
                        ui.colored_label(DIM, "aspect");
                        ui.horizontal(|ui| {
                            let shown = sz.shown_aspect();
                            for (a, b) in export::ASPECTS {
                                if ui
                                    .selectable_label(shown == Some((a, b)), format!("{a}:{b}"))
                                    .clicked()
                                {
                                    sz.set_aspect((a, b));
                                }
                            }
                            let mut lock = sz.lock;
                            if ui
                                .checkbox(&mut lock, "lock")
                                .on_hover_text("typing one side sets the other at this aspect")
                                .changed()
                            {
                                sz.set_lock(lock);
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.horizontal(|ui| {
                            let w = ui.add(
                                egui::TextEdit::singleline(&mut sz.width)
                                    .hint_text("width")
                                    .desired_width(56.0),
                            );
                            if w.changed() {
                                sz.width_edited();
                            }
                            ui.colored_label(DIM, "×");
                            let h = ui.add(
                                egui::TextEdit::singleline(&mut sz.height)
                                    .hint_text("height")
                                    .desired_width(56.0),
                            );
                            if h.changed() {
                                sz.height_edited();
                            }
                            text_ids.extend([w.id, h.id]);
                            match sz.get() {
                                Err(e) => ui.colored_label(ERROR, e),
                                Ok(size) => ui.colored_label(DIM, export::size_summary(size)),
                            };
                        });
                        ui.end_row();
                        // The multiplier (#215): every output's size times it.
                        ui.colored_label(DIM, "scale");
                        ui.horizontal(|ui| {
                            for (v, label) in export::SCALES {
                                if ui.selectable_label(s.scale == v, label).clicked() {
                                    s.scale = v;
                                    *scale = export::scale_text(v);
                                }
                            }
                            let t = ui.add(
                                egui::TextEdit::singleline(scale)
                                    .hint_text("factor")
                                    .desired_width(48.0),
                            )
                            .on_hover_text("any factor, such as 3 or 1/3");
                            text_ids.push(t.id);
                        });
                        ui.end_row();
                        ui.colored_label(DIM, "backend");
                        ui.horizontal(|ui| {
                            for b in export::BACKENDS {
                                if ui.selectable_label(s.backend == b, b.name()).clicked() {
                                    s.backend = b;
                                }
                            }
                        });
                        ui.end_row();
                    });
                ui.add_space(theme::GAP_L);
                ui.colored_label(DIM, "outputs");
                ui.add_space(theme::GAP_XS);
                let (base, factor) = (s.size, s.scale);
                egui::Grid::new("isoline-export-outputs")
                    .num_columns(7)
                    .spacing([theme::GAP_L, theme::GAP_S])
                    .show(ui, |ui| {
                        for (r, size) in s.rows.iter_mut().zip(row_sizes.iter_mut()) {
                            let name = r.name.clone();
                            let tip = if r.graph_on {
                                "exported by the graph"
                            } else {
                                "preview-only in the graph (#[export(false)])"
                            };
                            ui.checkbox(&mut r.on, name).on_hover_text(tip);
                            ui.colored_label(DIM, r.ty.name());
                            ui.horizontal(|ui| {
                                for f in export::FORMATS {
                                    if ui.selectable_label(r.format == f, f.ext()).clicked() {
                                        r.set_format(stem, f);
                                    }
                                }
                            });
                            ui.horizontal(|ui| {
                                for b in export::bit_choices(r.format) {
                                    if ui
                                        .selectable_label(r.bits == b, format!("{b}-bit"))
                                        .clicked()
                                    {
                                        r.bits = b;
                                    }
                                }
                            });
                            // Its own size (#215), empty for the dialog's,
                            // then what is written after the multiplier.
                            let z = ui
                                .add_enabled(
                                    r.on,
                                    egui::TextEdit::singleline(size)
                                        .hint_text(export::size_text(base))
                                        .desired_width(72.0),
                                )
                                .on_hover_text("its own size, N or WxH; empty for the size above");
                            text_ids.push(z.id);
                            let at = r.export_size(base, factor);
                            ui.add_enabled(
                                r.on,
                                egui::Label::new(
                                    egui::RichText::new(format!("→ {}×{}", at.0, at.1)).color(DIM),
                                ),
                            );
                            let t = ui.add_enabled(
                                r.on,
                                egui::TextEdit::singleline(&mut r.file)
                                    .desired_width(ui.available_width().max(120.0)),
                            );
                            text_ids.push(t.id);
                            ui.end_row();
                        }
                    });
                ui.add_space(theme::GAP_L);
                let where_ = match remember_at {
                    Some((p, true)) => format!("updates this graph's target in {}", p.display()),
                    Some((p, false)) => format!("adds a [[target]] to {}", p.display()),
                    None => "a [[target]] in isoline.toml next to the graph".into(),
                };
                // The box on its label's row; where it writes, wrapped
                // under the label, so a long path never pushes the box down.
                ui.checkbox(&mut s.remember, "remember settings");
                let indent = ui.spacing().icon_width + ui.spacing().icon_spacing;
                let under = ui
                    .available_rect_before_wrap()
                    .with_min_x(ui.max_rect().left() + indent);
                ui.scope_builder(egui::UiBuilder::new().max_rect(under), |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(where_).color(DIM)).wrap());
                });
                if !overrides.is_empty() {
                    ui.colored_label(
                        WARNING,
                        format!(
                            "the target overrides {}: Export uses the graph's values, and remembering drops the overrides",
                            overrides.join(", ")
                        ),
                    );
                }
                if untitled {
                    ui.colored_label(WARNING, "not saved yet: Export asks for a file name first");
                } else if dirty {
                    ui.colored_label(
                        WARNING,
                        "unsaved changes: Export saves the graph first (it bakes the saved file)",
                    );
                }
                if let Some(e) = error {
                    ui.colored_label(ERROR, e.as_str());
                }
                ui.add_space(theme::GAP_M);
                ui.colored_label(
                    DIM,
                    "Enter export · Tab, then Enter / Space, presses a button · Esc cancel",
                );
                // The primary button first: it ends up rightmost.
                theme::footer(ui, |ui| {
                    let label = if untitled || dirty {
                        "Save and export"
                    } else {
                        "Export"
                    };
                    if ui.add_enabled(!running, theme::primary(label)).clicked() {
                        action = Some(export::Action::Export);
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(export::Action::Cancel);
                    }
                });
                text_ids
            });
        d.text_ids = r.inner;
        self.export_browse |= browse;
        match action {
            Some(export::Action::Cancel) => {
                self.message = Some(("export cancelled".into(), DIM));
                return;
            }
            Some(export::Action::Export) => {
                if running {
                    d.error = Some("an export is already running".into());
                } else {
                    d.error = None;
                    self.export_go = true;
                }
            }
            None => {}
        }
        self.export = Some(d);
    }

    /// "Save changes?" before New, Open or Exit on a dirty buffer (#48).
    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(op) = self.confirm else {
            return;
        };
        let what = match op {
            Op::New => "starting a new graph",
            Op::Open => "opening another file",
            _ => "exiting",
        };
        let mut choice = self.confirm_key.take();
        let name = self.doc.name();
        let r = egui::Modal::new(Id::unique("isoline-confirm"))
            .frame(theme::dialog_frame())
            .show(ctx, |ui| confirm_body(ui, &name, what, &mut choice));
        if r.should_close() && choice.is_none() {
            choice = Some(Choice::Cancel);
        }
        self.confirm_ids = r.inner;
        if let Some(c) = choice {
            self.choose(ctx, op, c);
        }
    }

    fn overlays(&mut self, ctx: &egui::Context) {
        match &mut self.overlay {
            Overlay::Palette { query, selected } => {
                let mut run = None;
                let mut close = false;
                let matches: Vec<(&str, &str)> = PALETTE
                    .iter()
                    .copied()
                    .filter(|(c, d)| {
                        let q = query.to_lowercase();
                        c.contains(&q) || d.to_lowercase().contains(&q)
                    })
                    .collect();
                egui::Modal::new(Id::unique("palette"))
                    .frame(theme::popup_frame(ACCENT))
                    .show(ctx, |ui| {
                        // Narrower in a small window, so it never runs off
                        // screen (#193).
                        let room =
                            theme::dialog_room(ui.ctx().content_rect().width(), theme::PAD_POPUP);
                        ui.set_width(PALETTE_W.min(room));
                        let cw = theme::char_width(ui);
                        ui.horizontal(|ui| {
                            ui.colored_label(ACCENT, ">");
                            let r = ui.add(
                                egui::TextEdit::singleline(query)
                                    .frame(egui::Frame::NONE)
                                    .hint_text("command")
                                    .desired_width(f32::INFINITY),
                            );
                            r.request_focus();
                        });
                        theme::rule(ui);
                        // ↑ / ↓ and the hovered entry share one selection,
                        // as in the add-node list (#58).
                        let (down, up, moved) = ui.input(|i| {
                            (
                                i.key_pressed(Key::ArrowDown),
                                i.key_pressed(Key::ArrowUp),
                                i.pointer.delta() != egui::Vec2::ZERO,
                            )
                        });
                        *selected = palette::step(*selected, matches.len(), down, up);
                        let mut hovered = None;
                        for (i, (c, d)) in matches.iter().enumerate() {
                            let sel = i == *selected;
                            let color = if sel { ACCENT } else { TEXT };
                            // The command in one column, its description
                            // wrapped in the next (#193).
                            let row = theme::key_row(
                                ui,
                                egui::RichText::new(format!("{}:{c}", if sel { "▸" } else { " " }))
                                    .color(color),
                                PALETTE_KEY_COLS * cw,
                                egui::RichText::new(*d).color(color),
                            );
                            let r =
                                ui.interact(row, Id::unique(("palette-row", i)), Sense::click());
                            if r.clicked() {
                                run = Some(c.to_string());
                            }
                            if r.hovered() {
                                hovered = Some(i);
                            }
                        }
                        if let Some(row) = hovered {
                            let to = palette::hover(*selected, row, true, moved);
                            if to != *selected {
                                *selected = to;
                                ui.ctx().request_repaint();
                            }
                        }
                        if ui.input(|i| i.key_pressed(Key::Enter)) {
                            run = matches.get(*selected).map(|(c, _)| c.to_string());
                        }
                        if ui.input(|i| i.key_pressed(Key::Escape)) {
                            close = true;
                        }
                    });
                if close {
                    self.overlay = Overlay::None;
                }
                if let Some(c) = run {
                    self.overlay = Overlay::None;
                    self.run_command(ctx, &c);
                }
            }
            Overlay::Help => {
                let r = egui::Modal::new(Id::unique("help"))
                    .frame(theme::dialog_frame())
                    .show(ctx, |ui| {
                        help_body(ui);
                        theme::rule(ui);
                        ui.colored_label(DIM, "Esc, ? or q to close");
                        ui.input(|i| {
                            i.key_pressed(Key::Escape)
                                || i.events
                                    .iter()
                                    .any(|e| matches!(e, Event::Text(t) if t == "?" || t == "q"))
                        })
                    });
                if r.inner || r.should_close() {
                    self.overlay = Overlay::None;
                }
            }
            _ => {}
        }
    }
}

/// The "save changes?" dialog's contents: the question, the key hint and the
/// buttons, as wide as the hint (#203), or the window less a margin if that
/// is narrower (#193). Returns each button's id and choice, for Tab focus.
fn confirm_body(
    ui: &mut Ui,
    name: &str,
    what: &str,
    choice: &mut Option<Choice>,
) -> Vec<(Id, Choice)> {
    let hint = "Enter save · Tab, then Enter / Space, picks a button · Esc cancel";
    theme::fit_dialog(ui, theme::PAD_DIALOG, theme::line_cols(&[hint]));
    theme::dialog_title(ui, "unsaved changes");
    ui.colored_label(TEXT, format!("save {name} before {what}?"));
    ui.add_space(theme::GAP_M);
    ui.colored_label(DIM, hint);
    let mut ids = Vec::new();
    // Save, the first choice, is the primary: rightmost.
    theme::footer(ui, |ui| {
        for (k, c) in Choice::ALL.into_iter().enumerate() {
            let b = if k == 0 {
                ui.add(theme::primary(c.label()))
            } else {
                ui.button(c.label())
            };
            ids.push((b.id, c));
            if b.clicked() {
                *choice = Some(c);
            }
        }
    });
    ids
}

/// The key column of the `?` help, in characters (two of indent).
const HELP_KEY_COLS: f32 = 32.0;
/// The widest the `?` help gets, in characters: on a wide window the longest
/// rows wrap here rather than run the width of the screen (#193).
const HELP_MAX_COLS: f32 = 140.0;

/// The `?` help's title and rows: no wider than the window (less a margin)
/// nor [`HELP_MAX_COLS`], the keys in one column and each description wrapped
/// in its own (#193); the rows scroll past 75 % of the window's height.
fn help_body(ui: &mut Ui) {
    let cw = theme::char_width(ui);
    let room = theme::dialog_room(ui.ctx().content_rect().width(), theme::PAD_DIALOG);
    ui.set_max_width(room.min(HELP_MAX_COLS * cw));
    theme::dialog_title(ui, "isoline editor");
    let max_h = ui.ctx().content_rect().height() * 0.75;
    egui::ScrollArea::vertical()
        .max_height(max_h)
        .show(ui, |ui| {
            for (g, (group, rows)) in HELP.iter().enumerate() {
                if g > 0 {
                    ui.add_space(theme::GAP_M);
                }
                ui.colored_label(DIM, *group);
                for (k, d) in *rows {
                    theme::key_row(
                        ui,
                        egui::RichText::new(format!("  {k}")).color(ACCENT),
                        HELP_KEY_COLS * cw,
                        egui::RichText::new(*d).color(TEXT),
                    );
                }
            }
        });
}

/// The `?` help: groups of (keys or mouse action, what it does). Key names
/// follow one convention so a test can check them against the handlers:
/// rows are split on ` / `; a mouse action is written in lowercase words
/// (`click`, `drag`, …); a `:` row is a command `commands::parse` accepts.
const HELP: &[(&str, &[(&str, &str)])] = &[
    (
        "canvas",
        &[
            ("right-drag / middle-drag", "pan"),
            ("wheel / pinch", "zoom around the cursor"),
            (
                "f",
                "fit all nodes in view (also right-click on empty canvas)",
            ),
            (
                "click",
                "select a node and jump to its statement; on empty canvas, clear",
            ),
            ("Shift+click", "add / remove a node from the selection"),
            (
                "Ctrl+A",
                "select every node (the code pane, a node editor or a text field with the keyboard keeps its own select-all)",
            ),
            (
                "hover",
                "help: a node, port, builtin, palette entry or a name in code shows what it is",
            ),
            (
                "drag empty",
                "box-select nodes (Shift+drag adds, Ctrl+drag removes)",
            ),
            (
                "drag node",
                "move it (or the selection); writes #[pos], snapped to 20",
            ),
            (
                "Tab / dbl-click empty",
                "add a node, a param, an out or an expression (add, multiply, mix, …) at the cursor",
            ),
            (
                "right-click empty",
                "menu: fit view, show / hide all previews, add a param (int, float, vec2/3/4, color) or an out",
            ),
            (
                "p",
                "show / hide every node's preview thumbnail (a view setting, remembered; hidden ones are not baked)",
            ),
            (
                "click + on a port",
                "add a node or an out wired from that output (hover the port); on a vec2 input, a uv or texel node of its own wired into it",
            ),
            (
                "click pi or tau in the list",
                "under constant: a node of its own showing its value, kept once wired into a float input (saved on that node as #[pi(dx, dy)]); otherwise as a uv node, below",
            ),
            (
                "click uv or texel in the list",
                "under input: a node of its own, kept once wired (saved on that node as #[uv(dx, dy)]); unwired, it is not saved. A uv / texel node moves only when selected, not with the nodes it feeds; nodes added or wired from it share it. Del on it disconnects every node it feeds (an argument whose default is uv goes back to its default)",
            ),
            (
                "↑ / ↓ / Enter / Esc",
                "in the add-node list: type to filter, pick (or hover), insert, close; an operator symbol, + - * / or %, lists its operator first (add, subtract then negate, multiply, divide, mod); or type an expression, (_ + 7) / 4, fbm(_, 5, 7) or *3+2, where _ is the port's output (or a placeholder) and a leading operator puts it first; Enter adds it once it compiles",
            ),
        ],
    ),
    (
        "nodes",
        &[
            (
                "dbl-click node / Enter",
                "edit a block's body, or a let / param / out's whole statement",
            ),
            (
                "Enter / Esc",
                "in a node editor: Enter closes a one-line one; Esc or a click outside closes (alt-tab keeps it)",
            ),
            ("F2", "rename the selected node (updates every reference)"),
            ("Ctrl+D", "duplicate the selected nodes"),
            (
                "Ctrl+C / Ctrl+X",
                "on the canvas: copy / cut the selected nodes to the clipboard as isoline text (attributes, uv nodes and called fns included)",
            ),
            (
                "Ctrl+V",
                "on the canvas: paste isoline text under the mouse, layout kept; clashing names get fresh ones, names the file lacks are unwired",
            ),
            (
                "click path row",
                "click the name to type the path; … opens the file dialog; right-click: make relative / absolute; drop a file on it to replace",
            ),
            (
                "drag files in",
                "png / exr files dropped on the canvas become image nodes where they fall",
            ),
            (
                "Del",
                "delete the selected nodes (inputs wired to them reset)",
            ),
            (
                "right-click node",
                "menu: go to definition, edit (the whole statement), show / hide preview (blocks, lets, outs, vector and colour params), rename, set colour… / clear colour, edit doc, duplicate, delete, collapse, promote / inline, materialise as pass / make plain let (a `pass` node has a blue stripe and its grid as subtitle; a stacked-squares badge marks a node calling blur, distance_transform, …), bypass",
            ),
            (
                "dbl-click red error node",
                "a statement that doesn't parse: fix it in its editor; it can be moved or deleted (references reset); other nodes can be moved, renamed, deleted and edited, widgets and pickers wait for the fix",
            ),
        ],
    ),
    (
        "wiring",
        &[
            (
                "drag port to input",
                "wire an output into an input row: a block input's binding, one call argument, or an expression's name",
            ),
            (
                "drag port to node",
                "connect an output as an expression / out's source input",
            ),
            (
                "drag port to empty",
                "add a node there, wired from the port: the palette lists the nodes that take it (Esc cancels)",
            ),
            (
                "drag input to port",
                "wire from an input: drop it on an output (type feedback as from an output); a vec2 input dropped on empty canvas offers uv / texel",
            ),
            (
                "drag wired input to empty",
                "unplug it: a block input or argument reverts to its literal or default, an expression / out reference to a literal",
            ),
            (
                "click a wire",
                "select it (dashed wires come from params and uv)",
            ),
            ("Del / Backspace", "remove the selected wire"),
            (
                "Alt+click a wire",
                "disconnect it in one step, as Del does a selected wire (with Alt held, the wire under the cursor turns red)",
            ),
            (
                "right-click a wire or input",
                "menu: disconnect (and go to source, on a wire)",
            ),
            (
                "drag wired input to input",
                "move the wire to another input row",
            ),
            ("Esc", "while dragging a wire: cancel it"),
            (
                "drag a value",
                "scrub a literal input (Shift: finer); one undo step",
            ),
            (
                "click a value",
                "type a literal input, text selected (Enter sets, Esc cancels; an invalid value shows in red and is not set); a float also takes pi, tau and arithmetic on them (tau / 4), kept as written and shown as its value; also in the params pane",
            ),
            (
                "Tab / Shift+Tab",
                "while typing a value: set it and type the next / previous value of the node, then the next node",
            ),
            (
                "↑ / ↓",
                "while typing a number: nudge it one step (Shift ×0.1, Ctrl ×10); each is one undo step",
            ),
            (
                "click a swatch",
                "pick a colour: any colour literal or colour call (rgb8, hsv, …, written back in its own form), on its node, in the params or in code",
            ),
            ("click a dropdown", "pick an enum argument (basis, mode, …)"),
            (
                "click / drag a dimmed value",
                "an omitted argument's default: typing or scrubbing writes it (freq=8); setting the default again removes it; Tab skips dropdowns",
            ),
            (
                "dbl-click a chip",
                "an argument that is an expression: edit it in the node editor",
            ),
        ],
    ),
    (
        "code",
        &[
            (
                "i / Enter",
                "edit text (INSERT); Enter on a selected node opens its editor",
            ),
            ("Esc", "back to NORMAL"),
            (
                "gd",
                "go to the definition of the name under the cursor (a fn, param, let or block)",
            ),
            (
                "F2",
                "rename the param, let, block, out or fn under the cursor (at its definition or any use) and every reference; Enter renames (one undo step), Esc cancels. In NORMAL with nodes selected, F2 renames the selected node",
            ),
            (
                "Ctrl+Space",
                "in INSERT: list completions here (the list also opens as you type a name)",
            ),
            (
                "↑ / ↓ / Tab / Enter / Esc",
                "in the completion list: move, accept (a builtin writes its call with the required arguments), close it (INSERT stays)",
            ),
            (
                "a / A / I",
                "INSERT after the cursor / at the end of the line / at its first non-blank",
            ),
            (
                "o / O",
                "open a line below / above, with the same indent, in INSERT",
            ),
            (
                "Ctrl+` / Ctrl+~",
                "toggle INSERT / NORMAL like a terminal: opens the code pane, and leaving INSERT closes it again; a node editor stays open, paused",
            ),
            (
                "Ctrl+C / Ctrl+X",
                "in INSERT with nothing selected: copy / cut the whole line",
            ),
            (
                "Ctrl+V",
                "after a line copy or cut: paste the line above the cursor's line",
            ),
            (
                "Ctrl+Shift+O",
                "NORMAL, cursor in a path string: choose its file",
            ),
            (
                ":path browse / :path relative / :path absolute",
                "the path string under the code cursor: choose its file, or rewrite it",
            ),
            (
                ":paths relative / :paths absolute",
                "rewrite every path argument (also in the File menu); Save As rebases relative paths",
            ),
            ("e / Ctrl+E", "show / hide the code pane"),
            (
                "drag a pane border",
                "resize the panes (remembered across runs); dbl-click resets",
            ),
            ("click a diagnostic", "jump to it"),
        ],
    ),
    (
        "history",
        &[
            (
                "u / Ctrl+Z",
                "undo: params, wiring, moves, node edits, fmt and typing",
            ),
            (
                "Ctrl+Shift+Z / Ctrl+Y / Ctrl+R",
                "redo (Ctrl+R in NORMAL only)",
            ),
        ],
    ),
    (
        "view",
        &[
            ("1–9 / click a tab", "select output"),
            ("t", "cycle tile view 1×1 / 2×2 / 3×3"),
            ("c", "cycle channel rgb / r / g / b / a"),
            ("j / k / ↑ / ↓", "select param (a row per vector component)"),
            ("h / l / ← / →", "decrease / increase param"),
            ("H / L / Shift+← / Shift+→", "the same, ×10"),
            ("gg / G", "first / last param"),
            ("Space", "force re-bake"),
            ("?", "this help"),
        ],
    ),
    (
        "file",
        &[
            (
                "click File (top bar)",
                "menu: New, Open…, Save, Save As…, Export…, Exit",
            ),
            (
                "Ctrl+N",
                "new graph (asks to save, discard or cancel unsaved changes)",
            ),
            (
                "Ctrl+O",
                "open a file (native dialog; asks first, as above). When another program changes the open file it reloads in place (one undo step, \"external edit\"), merges into unsaved edits, or asks keep mine / take disk / show diff where both changed the same lines",
            ),
            (
                "Ctrl+S / :w [FILE]",
                "save (an untitled graph asks for a name; newer text on disk asks overwrite / merge / cancel first; a file deleted on disk is recreated)",
            ),
            ("Ctrl+Shift+S", "save as (native dialog)"),
            (
                "Ctrl+Shift+E / :export",
                "export textures: folder, size, outputs, PNG / EXR and bit depth, backend; \"remember settings\" writes a target to isoline.toml (same path as `isoline build`)",
            ),
            (
                "Enter / Esc",
                "in Export…: export (saving first) / cancel; a button Tab focused takes Enter instead",
            ),
            (
                "Ctrl+Q",
                "exit (asks first, as above; so does closing the window)",
            ),
            (
                "F5 / :bake [N]",
                "bake every output to disk (same path as `isoline build`)",
            ),
            (":", "command line"),
            ("Ctrl+P", "command palette (↑ / ↓ or hover, Enter runs)"),
            (
                "Tab / Enter / Space",
                "in a dialog or menu: focus a button, then press it",
            ),
            (":e FILE / :e! FILE", "open (! discards changes)"),
            (":q / :q! / :wq / :x", "quit"),
            (":fmt", "format the graph (also done on save)"),
            (
                ":size N|WxH|W:H",
                "preview size: square, W×H, or an aspect at the longer side",
            ),
            (
                ":backend cpu|gpu|auto",
                "preview backend (auto: GPU if available)",
            ),
            (":tile 1|2|3", "tile view"),
            (
                ":cancel",
                "stop a long preview bake between passes (or click ✕ by `pass 3/7` in the status line); the last image stays",
            ),
            (
                ":gpu-reset",
                "drop the preview's GPU device and pipelines and open a new one (bakes turned slow, or the device was lost); hover the bake time for where it goes",
            ),
            (":help", "this help"),
        ],
    ),
];

/// "undone · connected a → b", or just "undone" when there is no label.
/// The answer to "changed on disk" before a save (#103).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SaveChoice {
    Overwrite,
    Merge,
    Cancel,
}

/// The region a node editor on `ne.key` shows in `text`, found by name
/// (#103): a block's body, or a statement.
fn named_region(
    text: &str,
    compiled: &isoline_lang::Compiled,
    ne: &NodeEdit,
) -> Option<(usize, usize)> {
    match ne.kind {
        Kind::Body => compiled
            .blocks
            .iter()
            .find(|b| b.name == ne.key.name)
            .map(|b| {
                let r = nodecode::body_region(text, b.body_span);
                (r.start, r.end)
            }),
        Kind::Statement | Kind::Item => compiled
            .file
            .stmts
            .iter()
            .find(|s| s.name.name == ne.key.name && s.kind.keyword() == ne.key.kind)
            .map(|s| {
                let r = stmt_region(s);
                (r.start, r.end)
            }),
        Kind::Broken => None,
    }
}

fn with_label(verb: &str, label: Option<String>) -> String {
    match label {
        Some(l) => format!("{verb} · {l}"),
        None => verb.into(),
    }
}

fn fmt(color: Color32) -> TextFormat {
    TextFormat::simple(theme::mono(), color)
}

fn fmt_ms(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 10.0 {
        format!("{ms:.1}ms")
    } else {
        format!("{ms:.0}ms")
    }
}

/// Each diagnostic's message at the end of its line, in a laid-out text field
/// showing `text` (once per line).
/// The region of a whole statement, from its keyword (attributes left out).
/// The byte of `text` (a code field's text) whose glyph is under screen
/// point `p`, if any: not past the end of a line or below the text.
fn char_under(out: &egui::text_edit::TextEditOutput, text: &str, p: egui::Pos2) -> Option<usize> {
    let local = p - out.galley_pos;
    let c = out.galley.cursor_from_pos(local);
    let at = |i: usize| out.galley.pos_from_cursor(CCursor::new(i));
    // The nearest boundary may be after the glyph under the pointer.
    let mut i: usize = c.index.into();
    if i > 0 && local.x < at(i).left() {
        i -= 1;
    }
    let (start, end) = (at(i), at(i + 1));
    let inside = local.y >= start.top()
        && local.y <= start.bottom()
        && local.x >= start.left()
        && local.x < end.left()
        && (end.top() - start.top()).abs() < 1.0;
    let byte = doc::char_to_byte(text, i);
    (inside && byte < text.len()).then_some(byte)
}

fn stmt_region(s: &isoline_lang::ast::Stmt) -> Region {
    Region::plain(s.span.start as usize, s.span.end as usize)
}

fn paint_diags(
    ui: &Ui,
    out: &egui::text_edit::TextEditOutput,
    text: &str,
    diags: &[nodecode::Diag],
) {
    let painter = ui.painter_at(out.response.response.rect);
    let mut seen_lines = Vec::new();
    for (range, sev, msg) in diags {
        if range.start > text.len() || !text.is_char_boundary(range.start) {
            continue;
        }
        let eol = text[range.start..]
            .find('\n')
            .map_or(text.len(), |i| range.start + i);
        if seen_lines.contains(&eol) {
            continue;
        }
        seen_lines.push(eol);
        let pos = out
            .galley
            .pos_from_cursor(CCursor::new(doc::byte_to_char(text, eol)));
        let at =
            out.galley_pos + pos.right_top().to_vec2() + vec2(theme::char_width(ui) * 3.0, 0.0);
        let color = if *sev == Severity::Error {
            ERROR
        } else {
            WARNING
        };
        painter.text(
            at,
            egui::Align2::LEFT_TOP,
            format!("◂ {msg}"),
            theme::mono(),
            color.gamma_multiply(0.8),
        );
    }
}

/// One value of the params pane (#86): a label, `shown`, that a click turns
/// into a text field holding `raw`. Enter (or clicking away) gives the typed
/// text once [`widgets::checked`] accepts it as `like`; an invalid value
/// stays in the field in red with the reason on hover. Esc cancels.
fn param_value(
    ui: &mut Ui,
    typing: &mut Option<ParamTyping>,
    (param, comp): (usize, usize),
    shown: &str,
    raw: &str,
    like: widgets::Lit,
) -> Option<String> {
    let Some(ty) = typing
        .as_mut()
        .filter(|t| (t.param, t.comp) == (param, comp))
    else {
        let r =
            ui.add(egui::Label::new(egui::RichText::new(shown).color(TEXT)).sense(Sense::click()));
        if r.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        if r.clicked() {
            *typing = Some(ParamTyping {
                param,
                comp,
                buf: raw.trim().to_string(),
                like,
                fresh: true,
            });
        }
        return None;
    };
    let valid = widgets::checked(&ty.buf, ty.like);
    let w = theme::char_width(ui) * shown.chars().count().max(8) as f32;
    let r = ui.add(
        egui::TextEdit::singleline(&mut ty.buf)
            .desired_width(w)
            .text_color(if valid.is_ok() { TEXT } else { ERROR }),
    );
    if std::mem::take(&mut ty.fresh) {
        r.request_focus();
        if let Some(mut state) = egui::TextEdit::load_state(ui.ctx(), r.id) {
            let all = egui::text::CCursorRange::two(
                egui::text::CCursor::new(0),
                egui::text::CCursor::new(ty.buf.chars().count()),
            );
            state.cursor.set_char_range(Some(all));
            state.store(ui.ctx(), r.id);
        }
        return None;
    }
    if let Err(e) = &valid {
        ui.colored_label(ERROR, "✗").on_hover_text(e);
    }
    let (enter, esc) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if esc {
        *typing = None;
        None
    } else if enter {
        match valid {
            Ok(text) => {
                *typing = None;
                Some(text)
            }
            Err(_) => {
                r.request_focus();
                None
            }
        }
    } else if !r.has_focus() {
        *typing = None;
        valid.ok()
    } else {
        None
    }
}

/// The text field a code swatch belongs to (#50).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SwatchHost {
    /// The code pane.
    Code,
    /// The code editor open on a node.
    Node,
}

/// The room left before each colour literal in a code field for its swatch
/// (#50): a character and a half.
/// The code pane's selection `r` in `old` carried to `new` across a value
/// widget's edit ([`history::map_cursor`], #171).
fn carry_selection(old: &str, new: &str, r: CCursorRange) -> CCursorRange {
    let carry = |c: CCursor| {
        let at = doc::char_to_byte(old, c.index.into());
        CCursor::new(doc::byte_to_char(new, history::map_cursor(old, new, at)))
    };
    CCursorRange::two(carry(r.secondary), carry(r.primary))
}

fn swatch_space(ui: &Ui) -> f32 {
    (theme::char_width(ui) * 1.5).round()
}

/// The byte cursor of the text field `id` over `text`, for
/// [`code_layout`] (kept while the field is unfocused, so NORMAL mode still
/// shows the cursor line's attributes readable).
fn edit_cursor(ui: &Ui, id: Id, text: &str) -> Option<usize> {
    let state = egui::text_edit::TextEditState::load(ui.ctx(), id)?;
    let ch = state.cursor.char_range()?.primary.index.into();
    Some(doc::char_to_byte(text, ch))
}

/// Syntax-coloured layout of the code, with diagnostics underlined, and
/// `swatch` points of room before each colour literal for its swatch (0 for
/// none). `#[...]` attributes are faded, except on the line of the byte
/// `cursor` (#94).
fn code_layout(
    text: &str,
    diags: &[(std::ops::Range<usize>, Severity, String)],
    swatch: f32,
    cursor: Option<usize>,
) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    // Split classified spans further at diagnostic boundaries.
    let mut cuts: Vec<usize> = diags
        .iter()
        .flat_map(|(r, _, _)| [r.start, r.end])
        .collect();
    cuts.sort_unstable();
    // Where a swatch goes: before each colour literal and each colour
    // constructor call with literal arguments (#98).
    let swatches: Vec<usize> = if swatch > 0.0 {
        widgets::color_literals(text)
            .iter()
            .map(|(s, _)| s.start as usize)
            .collect()
    } else {
        Vec::new()
    };
    for (range, class) in classify_at(text, cursor) {
        let color = match class {
            Class::Attr => theme::ATTR,
            Class::AttrActive => DIM,
            Class::Keyword => ACCENT,
            Class::Number => OK,
            Class::Color => WARNING,
            Class::Comment => DIM,
            Class::Builtin => Color32::from_rgb(0xe4, 0xe4, 0xe4),
            Class::Punct => Color32::from_rgb(0x9a, 0x9a, 0x9a),
            Class::Text => TEXT,
        };
        let lead = if swatches.contains(&range.start) {
            swatch
        } else {
            0.0
        };
        let mut at = range.start;
        let ends = cuts
            .iter()
            .copied()
            .filter(|&c| c > range.start && c < range.end)
            .chain([range.end]);
        for end in ends {
            let mut f = fmt(color);
            if let Some((_, sev, _)) = diags
                .iter()
                .find(|(r, _, _)| (r.start <= at && at < r.end) || (r.is_empty() && r.start == at))
            {
                let c = if *sev == Severity::Error {
                    ERROR
                } else {
                    WARNING
                };
                f.underline = Stroke::new(1.0, c);
            }
            let space = if at == range.start { lead } else { 0.0 };
            job.append(&text[at..end], space, f);
            at = end;
        }
    }
    job
}

impl eframe::App for App {
    /// Before every frame, and while the window is minimized or covered
    /// (when eframe runs no frame at all, #139): take in finished bakes and
    /// answer the live session, so an external program is answered whether
    /// or not anyone looks.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive();
        if let Some(t) = self.pending
            && t.elapsed() >= DEBOUNCE
        {
            self.flush();
        } else if let Some(t) = self.pending {
            ctx.request_repaint_after(DEBOUNCE.saturating_sub(t.elapsed()));
        }
        self.serve_agent();
        if let Some(until) = self.agent.waiting() {
            ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
        }
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let mut profile = std::mem::replace(&mut self.profile, Profile::off());
        profile.frame(frame.info().cpu_usage, || self.frame(ui));
        self.profile = profile;
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(layout::STORAGE_KEY, self.layout.encode());
        storage.set_string(thumbs::STORAGE_KEY, thumbs::encode(self.thumbs.hidden()));
        storage.set_string(crate::session::STORAGE_KEY, self.agent.perm.name().into());
    }

    /// Only the pane sizes (and eframe's window size) persist, not egui's
    /// memory: text cursors and scroll offsets belong to the last file.
    fn persist_egui_memory(&self) -> bool {
        false
    }
}

impl App {
    /// One frame of the whole editor.
    fn frame(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.doc.dirty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.ask(&ctx, Op::Exit);
        }
        // An image file the graph reads changed on disk (#70): recompile,
        // which reloads it, so the preview and the thumbnails follow.
        if self.doc.images_changed() {
            self.doc.changed();
            self.after_compile();
        }
        if self.doc.reads_images() {
            ctx.request_repaint_after(crate::doc::IMAGE_POLL);
        }
        // The open file changed on disk (#103).
        self.watch_disk(&ctx);
        self.update_texture(&ctx);
        self.thumbs.upload(&ctx);
        if self.bake_job.is_some() || self.export_job.is_some() || self.compiling.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let title = files::title(&self.doc.name(), self.doc.dirty(), self.disk.deleted());
        if ctx.input(|i| i.viewport().title.as_deref() != Some(title.as_str())) {
            ctx.send_viewport_cmd(ViewportCommand::Title(title));
        }
        self.handle_keys(&ctx);
        if !self.insert && matches!(self.overlay, Overlay::None) {
            // Make sure NORMAL-mode keys never reach the text field.
            ctx.memory_mut(|m| m.surrender_focus(Id::unique(CODE_ID)));
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, CornerRadius::ZERO, BG);
        let row = theme::row_height(ui);
        let status_h = row + 2.0 * theme::STATUS_PAD_Y;
        let bar_h = row + 2.0 * theme::BAR_PAD_Y;
        let bar = full.with_max_y(full.top() + bar_h);
        let body = Rect::from_min_max(
            pos2(full.left(), bar.bottom()),
            pos2(full.right(), full.bottom() - status_h),
        );
        let status = full.with_min_y(body.bottom());
        // The preview and params panes follow their content until resized.
        let right = self.layout.rects(body, self.code_open, 0.0, 0.0).right();
        let h = right.height();
        let auto_preview = right.width().min(h * 0.62) + row * 2.0;
        let preview_h = self.layout.preview.map_or(auto_preview, |f| f * h);
        let auto_params = ((self.param_rows().len().max(1) as f32 + 1.5) * (row + 4.0) + 16.0)
            .min((h - preview_h) * 0.6);
        let rects = self
            .layout
            .rects(body, self.code_open, auto_preview, auto_params);
        let layout::Rects {
            graph: graph_r,
            code,
            preview: preview_r,
            params: params_r,
            diag: diag_r,
        } = rects;

        let name = self.doc.name();
        let lines = format!("{} lines", self.doc.text.matches('\n').count() + 1);
        let insert = self.insert;
        self.graph_canvas(ui, graph_r);
        if self.code_open {
            theme::pane(ui, code, &name, &lines, insert, |ui| self.code_pane(ui));
        } else {
            // Hiding the pane cancels its F2 field (#172).
            self.code_rename = None;
        }
        // A vim `a A I o O` is for the field that took the keyboard this frame.
        self.enter = None;
        let out_name = if self.no_outputs() {
            "no outputs".to_string()
        } else {
            self.output_names()
                .get(self.output)
                .map_or(String::new(), |(n, _)| n.clone())
        };
        let info = format!(
            "{} · tile {}×{}",
            crate::commands::size_label(self.doc.size),
            self.tile,
            self.tile
        );
        theme::pane(
            ui,
            preview_r,
            &format!("preview: {out_name}"),
            &info,
            false,
            |ui| self.preview_pane(ui),
        );
        theme::pane(ui, params_r, "params", "", !insert, |ui| {
            self.params_pane(ui)
        });
        theme::pane(ui, diag_r, "diagnostics", "", false, |ui| {
            self.diagnostics_pane(ui)
        });
        self.pane_borders(ui, &rects);
        let mut bar_ui = ui.new_child(egui::UiBuilder::new().max_rect(bar));
        self.menu_bar(&mut bar_ui);
        let mut status_ui = ui.new_child(egui::UiBuilder::new().max_rect(status));
        self.status_line(&mut status_ui, &ctx);
        self.overlays(&ctx);
        self.confirm_dialog(&ctx);
        self.disk_dialogs(&ctx);
        self.export_dialog(&ctx);
        theme::hand_cursor(&ctx);
        // Last, so a native dialog blocks after this frame is laid out.
        if let Some(op) = self.file_op.take()
            && self.confirm.is_none()
        {
            self.file(&ctx, op);
        }
        if std::mem::take(&mut self.export_browse) {
            self.browse_export_folder();
        }
        if std::mem::take(&mut self.export_go) {
            self.start_export();
        }
        self.agent_frame_end(&ctx);
    }
}

/// [`instances::share`] for a node added from a `uv` / `texel` node's
/// output (#169), when it was.
fn shared(text: String, name: &str, share: &Option<(String, (i64, i64))>) -> String {
    match share {
        Some((value, at)) => instances::share(&text, name, value, *at),
        None => text,
    }
}

#[cfg(test)]
mod help_tests {
    //! `HELP` against the handlers (#20). The key and character bindings are
    //! read from the sources of the modules that handle input, so a binding
    //! added without a help row, or a help row whose key nothing handles,
    //! fails here. Mouse rows can't be checked this cheaply (they are
    //! `Response` checks spread over the canvas), so they are skipped.

    use std::collections::BTreeSet;

    use super::HELP;
    use crate::commands;

    const SOURCES: &[&str] = &[
        include_str!("app.rs"),
        include_str!("files.rs"),
        include_str!("export.rs"),
        include_str!("canvas.rs"),
        include_str!("keys.rs"),
        include_str!("complete.rs"),
        include_str!("palette.rs"),
        include_str!("nodecode.rs"),
        include_str!("../../isoline-edit/src/refactor.rs"),
    ];

    const MOUSE: &[&str] = &["click", "drag", "wheel", "pinch", "hover"];

    /// A source file without its tests.
    fn code(src: &str) -> &str {
        src.split("#[cfg(test)]").next().unwrap_or(src)
    }

    /// Every `egui::Key` the editor's code names.
    fn handled_keys() -> BTreeSet<String> {
        let mut keys = BTreeSet::new();
        for src in SOURCES {
            let src = code(src);
            for (at, _) in src.match_indices("Key::") {
                // `Key::`, not `HistoryKey::`.
                if src[..at]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
                {
                    continue;
                }
                let name: String = src[at + 5..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                keys.insert(name);
            }
            // Copy, cut and paste reach the editor as events, not keys.
            for (event, key) in [("Copy", "C"), ("Cut", "X"), ("Paste", "V")] {
                if src.contains(&format!("Event::{event}")) {
                    keys.insert(key.to_string());
                }
            }
        }
        keys
    }

    /// The characters `App::normal_char` matches on.
    fn handled_chars() -> BTreeSet<char> {
        let src = code(SOURCES[0]);
        let body = &src[src.find("fn normal_char").expect("normal_char")..];
        let body = &body[..body.find("\n    }\n").expect("end of normal_char")];
        let mut chars = BTreeSet::new();
        for line in body.lines().map(str::trim) {
            if !line.starts_with('\'') {
                continue;
            }
            // `'a' | 'A' => …` binds each alternative.
            let pat = line.split("=>").next().unwrap_or(line);
            for alt in pat.split(" | ") {
                let Some(rest) = alt.trim().strip_prefix('\'') else {
                    continue;
                };
                let first = rest.chars().next().unwrap();
                match rest.split_once("..='") {
                    Some((_, to)) => chars.extend(first..=to.chars().next().unwrap()),
                    None => {
                        chars.insert(first);
                    }
                }
            }
        }
        chars
    }

    /// The help's (keys, characters, `:` commands).
    fn help() -> (BTreeSet<String>, BTreeSet<char>, Vec<&'static str>) {
        let (mut keys, mut chars, mut cmds) = (BTreeSet::new(), BTreeSet::new(), Vec::new());
        for (_, rows) in HELP {
            for (k, _) in *rows {
                for tok in k.split(" / ").map(str::trim) {
                    if tok.len() > 1 && tok.starts_with(':') {
                        cmds.push(tok);
                        continue;
                    }
                    if MOUSE.iter().any(|m| tok.contains(m)) {
                        continue;
                    }
                    let (modded, key) = match tok.rsplit_once('+') {
                        Some((_, k)) => (true, k),
                        None => (false, tok),
                    };
                    let named = match key {
                        "Esc" => Some("Escape"),
                        // Ctrl+~ is Ctrl+Shift+` (#44).
                        "`" | "~" => Some("Backtick"),
                        "Del" => Some("Delete"),
                        "Backspace" => Some("Backspace"),
                        "↑" => Some("ArrowUp"),
                        "↓" => Some("ArrowDown"),
                        "←" => Some("ArrowLeft"),
                        "→" => Some("ArrowRight"),
                        "Enter" | "Tab" | "Space" | "F2" | "F5" => Some(key),
                        _ => None,
                    };
                    if let Some(n) = named {
                        keys.insert(n.to_string());
                    } else if modded {
                        keys.insert(key.to_string());
                    } else if let Some((a, b)) = key.split_once('–') {
                        let c = |s: &str| s.chars().next().unwrap();
                        chars.extend(c(a)..=c(b));
                    } else {
                        chars.extend(key.chars());
                    }
                }
            }
        }
        (keys, chars, cmds)
    }

    #[test]
    fn help_keys_match_the_handlers() {
        let (keys, chars, _) = help();
        assert_eq!(keys, handled_keys(), "help keys vs Key:: in the code");
        assert_eq!(chars, handled_chars(), "help characters vs normal_char");
    }

    #[test]
    fn help_commands_parse_and_cover_the_palette() {
        let (_, _, cmds) = help();
        for c in &cmds {
            let line = c
                .replace(" [FILE]", "")
                .replace(" [N]", "")
                .replace("N|WxH|W:H", "N")
                .replace("FILE", "a.isoline")
                .replace(" N", " 512")
                .replace("cpu|gpu|auto", "cpu")
                .replace("1|2|3", "2");
            assert!(
                commands::parse(&line).is_ok(),
                "help row `{c}` does not parse"
            );
        }
        for (p, _) in commands::PALETTE {
            let head = p.split_whitespace().next().unwrap();
            assert!(
                cmds.iter()
                    .any(|c| c[1..].split_whitespace().next() == Some(head)),
                "palette command `{p}` is not in the help"
            );
        }
    }

    /// `HELP` as Markdown, `docs/reference/editor-keys.md`: one table per
    /// group, keys as code and mouse actions as words.
    fn markdown() -> String {
        let code = |t: &str| {
            if t.contains('`') {
                format!("`` {t} ``")
            } else {
                format!("`{t}`")
            }
        };
        let cell = |t: &str| t.replace('|', "\\|");
        let mut s = String::from(
            "# Editor keys\n\n\
             <!-- Generated from the editor's `?` help (`HELP` in crates/isoline-editor/src/app.rs);\n     \
             do not edit by hand. A test fails when this file is out of date: regenerate it with\n     \
             `ISOLINE_BLESS=1 cargo test -p isoline-editor editor_keys_doc`. -->\n\n\
             Every key and mouse action in the editor, as `?` shows them inside it.\n\
             [Using the editor](../guides/editor.md) explains them in context. NORMAL and\n\
             INSERT are the code pane's modes: INSERT while you type, NORMAL otherwise.\n",
        );
        for (group, rows) in HELP {
            s.push_str(&format!("\n## {group}\n\n| Keys | Action |\n|---|---|\n"));
            for (k, d) in *rows {
                let keys: Vec<String> = k
                    .split(" / ")
                    .map(|t| {
                        if MOUSE.iter().any(|m| t.contains(m)) {
                            t.to_string()
                        } else {
                            code(t)
                        }
                    })
                    .collect();
                s.push_str(&format!("| {} | {} |\n", cell(&keys.join(" / ")), cell(d)));
            }
        }
        s
    }

    /// docs/reference/editor-keys.md is generated from `HELP`; keep them in
    /// sync. Regenerate with
    /// `ISOLINE_BLESS=1 cargo test -p isoline-editor editor_keys_doc`.
    #[test]
    fn editor_keys_doc_is_up_to_date() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/reference/editor-keys.md");
        let want = markdown();
        if std::env::var_os("ISOLINE_BLESS").is_some() {
            std::fs::write(&path, &want).unwrap();
        }
        let have = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            have == want,
            "docs/reference/editor-keys.md is stale: run \
             `ISOLINE_BLESS=1 cargo test -p isoline-editor editor_keys_doc`"
        );
    }
}

/// A preview tab's export eye's width (#152).
const TAB_EYE_W: f32 = 16.0;

/// The rows tabs `widths` wide take in `room`, each tab whole on its row.
fn tab_rows(widths: &[f32], room: f32) -> usize {
    let mut rows = 1;
    let mut used = 0.0;
    for &w in widths {
        if used > 0.0 && used + w > room {
            rows += 1;
            used = 0.0;
        }
        used += w;
    }
    rows
}

/// One preview tab (#152, #215).
struct OutputTab {
    name: String,
    /// Not `#[export(false)]`.
    export: bool,
    /// Its size readout (`auto`, `512²`, `2048×1024`).
    size: Option<String>,
    /// Its `out` statement, when the eye can write.
    stmt: Option<usize>,
}

/// The preview pane's layout (#148): the square the picture had before
/// non-square sizes (as large as fits above the output tabs, centred across,
/// at the top), and the picture at the preview's aspect, centred in that
/// square: letterboxed, never stretched. The tabs go under the square, so
/// they stay put whatever the aspect, and a square picture is the square.
fn preview_rects(avail: Rect, tabs_h: f32, size: (u32, u32)) -> (Rect, Rect) {
    let side = avail.width().min(avail.height() - tabs_h).max(16.0);
    let square = Rect::from_min_size(
        pos2(avail.center().x - side / 2.0, avail.top()),
        vec2(side, side),
    );
    let img = if size.0 == size.1 {
        square
    } else {
        crate::thumbs::fit(square, size)
    };
    (square, img)
}

#[cfg(test)]
mod preview_rects_tests {
    use super::*;

    /// A square preview fills the square as before; 2:1 and 1:2 are
    /// centred in it both ways; the square (and so the tabs) is the same
    /// for every aspect.
    #[test]
    fn non_square_previews_are_centred_in_the_square() {
        let avail = Rect::from_min_size(pos2(0.0, 10.0), vec2(300.0, 230.0));
        let (sq, img) = preview_rects(avail, 30.0, (512, 512));
        assert_eq!(
            sq,
            Rect::from_min_size(pos2(50.0, 10.0), vec2(200.0, 200.0))
        );
        assert_eq!(img, sq);
        let (sq2, wide) = preview_rects(avail, 30.0, (512, 256));
        assert_eq!(sq2, sq);
        assert_eq!(
            wide,
            Rect::from_min_size(pos2(50.0, 60.0), vec2(200.0, 100.0))
        );
        let (sq3, tall) = preview_rects(avail, 30.0, (256, 512));
        assert_eq!(sq3, sq);
        assert_eq!(
            tall,
            Rect::from_min_size(pos2(100.0, 10.0), vec2(100.0, 200.0))
        );
    }

    /// The output tabs (#152, #215) take as many rows as they need, each
    /// tab whole on one row.
    #[test]
    fn tabs_wrap_whole() {
        assert_eq!(tab_rows(&[], 100.0), 1);
        assert_eq!(tab_rows(&[40.0, 50.0], 100.0), 1);
        assert_eq!(tab_rows(&[40.0, 50.0, 20.0], 100.0), 2);
        // A tab wider than the room still takes one row.
        assert_eq!(tab_rows(&[150.0, 30.0], 100.0), 2);
        assert_eq!(tab_rows(&[150.0], 100.0), 1);
    }
}

#[cfg(test)]
mod help_modal_tests {
    //! The `?` help fits the window it opens in (#193).
    use super::{HELP_MAX_COLS, help_body};
    use crate::theme;
    use egui::{Id, Pos2, Rect, vec2};

    /// The help modal's outer rect, and the char width, in a window `w`×`h`.
    fn help_rect(w: f32, h: f32) -> (Rect, f32) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
        let mut cw = 0.0;
        // A few frames: the modal sizes itself, then centres.
        for _ in 0..4 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                cw = theme::char_width(ui);
                egui::Modal::new(Id::unique("help-test"))
                    .frame(theme::dialog_frame())
                    .show(ui.ctx(), help_body);
            });
            out.textures_delta.clear();
        }
        let r = ctx
            .memory(|m| m.area_rect(Id::unique("help-test")))
            .expect("the modal was drawn");
        (r, cw)
    }

    #[test]
    fn help_fits_a_narrow_window() {
        let (r, _) = help_rect(700.0, 900.0);
        assert!(r.left() >= theme::DIALOG_MARGIN - 0.5, "{r:?}");
        assert!(r.right() <= 700.0 - theme::DIALOG_MARGIN + 0.5, "{r:?}");
        assert!(r.height() <= 900.0, "{r:?}");
    }

    #[test]
    fn help_is_capped_on_a_wide_window() {
        let (r, cw) = help_rect(2560.0, 1440.0);
        // The frame's padding and stroke, and room for the scroll bar.
        let pads = 2.0 * (theme::PAD_DIALOG + 1.0) + theme::GAP_M;
        assert!(r.width() <= HELP_MAX_COLS * cw + pads + 0.5, "{r:?}");
        // The cap, not the window, sets the width: the longest rows wrap.
        assert!(r.width() >= HELP_MAX_COLS * cw * 0.9, "{r:?}");
        assert!(r.left() > 0.0 && r.right() < 2560.0, "{r:?}");
    }
}

#[cfg(test)]
mod confirm_modal_tests {
    //! The unsaved-changes dialog is as wide as its text on a wide window
    //! (#203) and still fits a narrow one (#193).
    use super::confirm_body;
    use crate::theme;
    use egui::{Id, Pos2, Rect, vec2};

    /// The dialog's outer rect, and the char width, in a window `w`×`h`.
    fn confirm_rect(w: f32, h: f32) -> (Rect, f32) {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
        let mut cw = 0.0;
        // A few frames: the modal sizes itself, then centres.
        for _ in 0..4 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                cw = theme::char_width(ui);
                egui::Modal::new(Id::unique("confirm-test"))
                    .frame(theme::dialog_frame())
                    .show(ui.ctx(), |ui| {
                        confirm_body(ui, "untitled.iso", "opening another file", &mut None)
                    });
            });
            out.textures_delta.clear();
        }
        let r = ctx
            .memory(|m| m.area_rect(Id::unique("confirm-test")))
            .expect("the modal was drawn");
        (r, cw)
    }

    #[test]
    fn confirm_is_compact_on_a_wide_window() {
        let (r, cw) = confirm_rect(2560.0, 1440.0);
        // Its longest line, the key hint, is 66 characters.
        assert!(r.width() <= 90.0 * cw, "{r:?}");
        assert!(r.width() < 2560.0 / 3.0, "{r:?}");
        assert!(r.width() >= 40.0 * cw, "{r:?}");
    }

    #[test]
    fn confirm_fits_a_narrow_window() {
        let (r, _) = confirm_rect(400.0, 600.0);
        assert!(r.left() >= theme::DIALOG_MARGIN - 0.5, "{r:?}");
        assert!(r.right() <= 400.0 - theme::DIALOG_MARGIN + 0.5, "{r:?}");
        let (r, _) = confirm_rect(700.0, 900.0);
        assert!(r.left() >= theme::DIALOG_MARGIN - 0.5, "{r:?}");
        assert!(r.right() <= 700.0 - theme::DIALOG_MARGIN + 0.5, "{r:?}");
    }
}

#[cfg(test)]
mod code_layout_tests {
    use super::*;

    /// Each well-formed colour literal gets room for its swatch (#50); the
    /// text itself is laid out unchanged.
    /// #171: a drag on `a - 0.4` across zero leaves the code pane's cursor
    /// on the same line and column, frame after frame, whether it sits on
    /// the next line or before the literal.
    #[test]
    fn value_drags_keep_the_code_cursor() {
        let frames = ["a - 0.4", "a - 0.1", "a - -0.1", "a - -0.25", "a - 0.3"];
        let text = |v: &str| {
            format!(
                "let a = uv.x
let b = {v}
out o = b
"
            )
        };
        let next = |t: &str| doc::byte_to_char(t, t.find("out").unwrap() + 2);
        let before = |t: &str| doc::byte_to_char(t, t.find("a - ").unwrap());
        let mut old = text(frames[0]);
        let mut r = CCursorRange::two(CCursor::new(before(&old)), CCursor::new(next(&old)));
        for v in &frames[1..] {
            let new = text(v);
            r = carry_selection(&old, &new, r);
            assert_eq!(usize::from(r.primary.index), next(&new), "{v}");
            assert_eq!(usize::from(r.secondary.index), before(&new), "{v}");
            old = new;
        }
    }

    #[test]
    fn colour_literals_get_swatch_room() {
        let text = "param t = #fc8\nout o = gradient_map(uv.x, [0.0: #1a1c2c, 1.0: #fff]) * t\n";
        let job = code_layout(text, &[], 12.0, None);
        assert_eq!(job.text, text);
        let spaced: Vec<&str> = job
            .sections
            .iter()
            .filter(|s| s.leading_space > 0.0)
            .map(|s| &text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(spaced, ["#fc8", "#1a1c2c", "#fff"]);
        let none = code_layout(text, &[], 0.0, None);
        assert!(none.sections.iter().all(|s| s.leading_space == 0.0));
    }
}
