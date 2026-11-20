//! The editor window: code, graph, preview, params, diagnostics and a status
//! line, laid out as box-drawn panes (docs/DESIGN.md §14.2).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{
    Color32, ColorImage, CornerRadius, Event, Id, Key, Modifiers, Rect, Sense, Stroke,
    TextureHandle, TextureOptions, Ui, ViewportCommand, pos2, vec2,
};
use isoline_core::{Baked, Type};
use isoline_lang::Severity;
use isoline_lang::ast::StmtKind;

use crate::commands::{self, Command, PALETTE, PreviewBackend};
use crate::doc::{self, Document};
use crate::graph;
use crate::highlight::{Class, classify};
use crate::preview::{Done, Job, Preview};
use crate::theme::{self, ACCENT, BG, BORDER, DIM, ERROR, OK, TEXT, WARNING};
use crate::wiring;

const DEBOUNCE: Duration = Duration::from_millis(120);
const CODE_ID: &str = "isoline-code";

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

#[derive(Clone, Copy)]
enum Wire {
    /// Make node `from` the source input of node `to` (graph indices).
    Connect { from: usize, to: usize },
    /// Replace references to `node` inside `inside` by `node`'s input.
    Bypass { node: usize, inside: usize },
}

enum Overlay {
    None,
    Command(String),
    Palette { query: String, selected: usize },
    Help,
}

struct LastBake {
    baked: Baked,
    backend: PreviewBackend,
    elapsed: Duration,
    generation: u64,
}

pub struct App {
    doc: Document,
    preview: Preview,
    texture: Option<TextureHandle>,
    last: Option<LastBake>,
    texture_dirty: bool,
    /// Bake error from the worker (shown in diagnostics).
    bake_error: Option<String>,
    /// Text changed at this instant; recompile once it is `DEBOUNCE` old.
    pending: Option<Instant>,
    submitted: u64,
    overlay: Overlay,
    insert: bool,
    output: usize,
    tile: u32,
    channel: Channel,
    param: usize,
    backend: PreviewBackend,
    graph: Vec<graph::Node>,
    cursor: usize,
    /// Move the code cursor here (char index) on the next frame.
    jump: Option<usize>,
    pending_g: bool,
    message: Option<(String, Color32)>,
    bake_job: Option<Receiver<(u8, Vec<String>)>>,
    log: Vec<String>,
    allow_close: bool,
    /// Slider ranges for params without a declared range, fixed when first
    /// seen so the slider does not drift as the value changes.
    ranges: std::collections::HashMap<String, (f64, f64)>,
    /// Params and outputs of the last error-free compile, shown (read-only)
    /// while a parse error hides the current ones.
    good_params: Vec<isoline_lang::ParamInfo>,
    good_outputs: Vec<(String, Type)>,
    /// Graph node being dragged (to connect it to another node).
    drag_from: Option<usize>,
    /// Text before each param / wiring / fmt edit, for `u`.
    history: Vec<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> App {
        theme::apply(&cc.egui_ctx);
        let size = 512;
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
        let mut app = App {
            graph: graph::build(&doc.compiled.file),
            doc,
            preview,
            texture: None,
            last: None,
            texture_dirty: false,
            bake_error: None,
            pending: None,
            submitted: u64::MAX,
            overlay: Overlay::None,
            insert: false,
            output: 0,
            tile: 1,
            channel: Channel::Rgb,
            param: 0,
            backend: PreviewBackend::Cpu,
            cursor: 0,
            jump: None,
            pending_g: false,
            message: message.or(Some((
                ":help for keys · i to edit · Ctrl+P for commands".into(),
                DIM,
            ))),
            bake_job: None,
            log: Vec::new(),
            allow_close: false,
            ranges: std::collections::HashMap::new(),
            good_params: Vec::new(),
            good_outputs: Vec::new(),
            drag_from: None,
            history: Vec::new(),
        };
        app.remember_good();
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

    fn after_compile(&mut self) {
        self.remember_good();
        self.graph = graph::build(&self.doc.compiled.file);
        let n = self.doc.compiled.params.len();
        self.param = self.param.min(n.saturating_sub(1));
        self.submit();
    }

    fn submit(&mut self) {
        if self.submitted == self.doc.generation {
            return;
        }
        if let Some(p) = &self.doc.compiled.program {
            self.submitted = self.doc.generation;
            self.preview.submit(Job {
                generation: self.doc.generation,
                program: Arc::new(p.clone()),
                size: self.doc.size,
                backend: self.backend,
            });
        }
    }

    fn force_rebake(&mut self) {
        self.submitted = u64::MAX;
        self.submit();
    }

    fn receive(&mut self) {
        if let Some(Done {
            generation,
            baked,
            backend,
            elapsed,
            note,
        }) = self.preview.poll()
        {
            if let Some(n) = note {
                self.log.push(n.clone());
                self.message = Some((n, DIM));
            }
            match baked {
                Ok(baked) => {
                    self.last = Some(LastBake {
                        baked,
                        backend,
                        elapsed,
                        generation,
                    });
                    self.bake_error = None;
                    self.texture_dirty = true;
                }
                Err(e) => self.bake_error = Some(e),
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
            self.log = lines;
        }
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
        r.0 = r.0.min(p.value);
        r.1 = r.1.max(p.value);
        *r
    }

    fn nudge_param(&mut self, steps: f64) {
        self.flush();
        if self.param >= self.doc.compiled.params.len() {
            return;
        }
        let (lo, hi) = self.range_of(self.param);
        let p = &self.doc.compiled.params[self.param];
        let step = if p.ty == Type::Int {
            1.0
        } else {
            (hi - lo) / 100.0
        };
        let v = p.value + step * steps;
        self.checkpoint();
        if self.doc.set_param(self.param, v) {
            self.after_compile();
        }
    }

    fn select_stmt(&mut self, stmt: usize) {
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
                match Document::open(&path, self.doc.size) {
                    Ok(d) => {
                        self.doc = d;
                        self.ranges.clear();
                        self.output = 0;
                        self.param = 0;
                        self.last = None;
                        self.texture = None;
                        self.submitted = u64::MAX;
                        self.after_compile();
                        self.message = Some((format!("opened {}", path.display()), DIM));
                    }
                    Err(e) => self.message = Some((format!("{}: {e}", path.display()), ERROR)),
                }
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
            Command::Size(n) => {
                self.doc.set_size(n);
                self.pending = None;
                self.after_compile();
                self.message = Some((format!("preview {n}²"), DIM));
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
        }
    }

    /// Format the buffer, keeping the cursor on the same line and column.
    fn format(&mut self) -> Result<bool, String> {
        self.flush();
        let (line, col) = doc::line_col(&self.doc.text, self.cursor);
        let before = self.doc.text.clone();
        let changed = self.doc.format()?;
        if changed && self.history.last() != Some(&before) {
            self.history.push(before);
        }
        if changed {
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

    /// Save (formatting first, as the design asks, when the buffer parses).
    fn write(&mut self, path: Option<PathBuf>) {
        let fmt_note = match self.format() {
            Ok(true) => " (formatted)",
            Ok(false) => "",
            Err(_) => " (not formatted: parse errors)",
        };
        let r = match path {
            Some(p) => self.doc.save_as(p),
            None => self.doc.save(),
        };
        self.message = Some(match r {
            Ok(p) => (format!("wrote {}{fmt_note}", p.display()), OK),
            Err(e) => (e.to_string(), ERROR),
        });
    }

    /// `:bake` runs `isoline build FILE` in-process (same code path as the CLI).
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
            use isoline_cli::cmd::build::{self, BuildArgs};
            let term = isoline_cli::term::Term::capture();
            let args = BuildArgs {
                paths: vec![path],
                size,
                ..BuildArgs::default()
            };
            let code = match build::find_manifest(None)
                .map_err(|e| (isoline_cli::EXIT_USAGE, e))
                .and_then(|m| build::resolve_targets(&args, m.as_ref()))
            {
                Ok(targets) => {
                    build::build_targets(&term, &build::Baker::default(), &targets, &args.compile)
                }
                Err((code, msg)) => {
                    term.verb("error", msg);
                    code
                }
            };
            let _ = tx.send((code, term.take_lines()));
        });
    }

    // ---- input ------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Global shortcuts.
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S)) {
            self.write(None);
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
        if self.insert || !matches!(self.overlay, Overlay::None) {
            return;
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            self.undo();
        }
        // NORMAL mode: keys drive params, outputs and the preview.
        let events = ctx.input_mut(|i| std::mem::take(&mut i.events));
        let mut keep = Vec::new();
        for e in events {
            match &e {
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
                } if modifiers.is_none() || *modifiers == Modifiers::SHIFT => match key {
                    Key::Space => self.force_rebake(),
                    Key::ArrowUp => self.param = self.param.saturating_sub(1),
                    Key::ArrowDown => self.next_param(1),
                    Key::ArrowLeft => self.nudge_param(if modifiers.shift { -10.0 } else { -1.0 }),
                    Key::ArrowRight => self.nudge_param(if modifiers.shift { 10.0 } else { 1.0 }),
                    Key::Enter => self.insert_mode(),
                    _ => keep.push(e),
                },
                _ => keep.push(e),
            }
        }
        ctx.input_mut(|i| i.events = keep);
    }

    fn next_param(&mut self, by: usize) {
        let n = self.doc.compiled.params.len();
        if n > 0 {
            self.param = (self.param + by).min(n - 1);
        }
    }

    fn insert_mode(&mut self) {
        self.insert = true;
        self.jump
            .get_or_insert(doc::byte_to_char(&self.doc.text, self.cursor));
    }

    fn normal_char(&mut self, c: char) {
        let g = std::mem::take(&mut self.pending_g);
        match c {
            'i' => self.insert_mode(),
            ':' => self.overlay = Overlay::Command(String::new()),
            '?' => self.overlay = Overlay::Help,
            't' => self.tile = self.tile % 3 + 1,
            'c' => {
                self.channel = self.channel.next();
                self.texture_dirty = true;
            }
            'j' => self.next_param(1),
            'k' => self.param = self.param.saturating_sub(1),
            'h' => self.nudge_param(-1.0),
            'l' => self.nudge_param(1.0),
            'H' => self.nudge_param(-10.0),
            'L' => self.nudge_param(10.0),
            'g' if g => self.param = 0,
            'g' => self.pending_g = true,
            'u' => self.undo(),
            'G' => self.param = self.doc.compiled.params.len().saturating_sub(1),
            '1'..='9' => self.set_output(c as usize - '1' as usize),
            _ => {}
        }
    }

    // ---- panes ------------------------------------------------------------

    fn code_pane(&mut self, ui: &mut Ui) {
        let diags: Vec<(std::ops::Range<usize>, Severity, String)> = self
            .doc
            .compiled
            .diagnostics
            .iter()
            .filter_map(|d| {
                d.primary
                    .as_ref()
                    .map(|l| (l.span.range(), d.severity, d.message.clone()))
            })
            .collect();
        let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            let job = code_layout(buf.as_str(), &diags);
            ui.ctx().fonts_mut(|f| f.layout_job(job))
        };
        let id = Id::unique(CODE_ID);
        if let Some(ch) = self.jump.take() {
            let mut state = egui::text_edit::TextEditState::load(ui.ctx(), id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(CCursorRange::one(CCursor::new(ch))));
            state.store(ui.ctx(), id);
            if self.insert {
                ui.ctx().memory_mut(|m| m.request_focus(id));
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
                    let out = egui::TextEdit::multiline(&mut self.doc.text)
                        .id(id)
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY)
                        .desired_rows(line_count.max(20))
                        .lock_focus(true)
                        .layouter(&mut layouter)
                        .show(ui);
                    let resp = &out.response.response;
                    if resp.has_focus() {
                        self.insert = true;
                    } else if self.insert
                        && (resp.lost_focus() || !ui.ctx().memory(|m| m.focused().is_some()))
                    {
                        self.insert = false;
                    }
                    if let Some(r) = out.cursor_range {
                        self.cursor = doc::char_to_byte(&self.doc.text, r.primary.index.into());
                    }
                    if self.doc.text != before {
                        self.pending = Some(Instant::now());
                    }
                    // Inline diagnostics at the end of each offending line.
                    let painter = ui.painter_at(resp.rect);
                    let mut seen_lines = Vec::new();
                    for (range, sev, msg) in &diags {
                        let text = &self.doc.text;
                        if range.start > text.len() {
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
                        let at = out.galley_pos
                            + pos.right_top().to_vec2()
                            + vec2(theme::char_width(ui) * 3.0, 0.0);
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
                });
            });
    }

    fn graph_pane(&mut self, ui: &mut Ui) {
        let ch = theme::char_width(ui);
        let rh = theme::row_height(ui);
        let layers = self
            .graph
            .iter()
            .map(|n| n.layer)
            .max()
            .map_or(0, |l| l + 1);
        let mut col_x = vec![0.0f32; layers + 1];
        for l in 0..layers {
            let w = self
                .graph
                .iter()
                .filter(|n| n.layer == l)
                .map(|n| n.label().chars().count())
                .max()
                .unwrap_or(0);
            col_x[l + 1] = col_x[l] + (w as f32 + 4.0) * ch;
        }
        let rows = self.graph.iter().map(|n| n.row + 1).max().unwrap_or(0);
        let row_gap = rh * 1.6;
        let size = vec2(col_x[layers] + ch, rows as f32 * row_gap + rh);
        let selected = self.doc.statement_at(self.cursor);
        let mut clicked = None;
        let mut wire: Option<Wire> = None;
        egui::ScrollArea::both()
            .id_salt("graph-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let p = ui.painter_at(ui.clip_rect());
                let node_rect = |n: &graph::Node| {
                    let w = n.label().chars().count() as f32 * ch;
                    Rect::from_min_size(
                        rect.min + vec2(col_x[n.layer] + ch, n.row as f32 * row_gap + 2.0),
                        vec2(w, rh),
                    )
                };
                // Edges first, orthogonal like box drawing.
                for n in &self.graph {
                    let to = node_rect(n);
                    for &d in &n.deps {
                        let from = node_rect(&self.graph[d]);
                        let hot = selected.is_some()
                            && (n.stmt == selected || self.graph[d].stmt == selected);
                        let stroke = Stroke::new(1.0, if hot { ACCENT } else { BORDER });
                        let a = from.right_center() + vec2(ch * 0.5, 0.0);
                        let b = to.left_center() - vec2(ch * 0.5, 0.0);
                        let mx = b.x - ch;
                        p.line_segment([a, pos2(mx, a.y)], stroke);
                        p.line_segment([pos2(mx, a.y), pos2(mx, b.y)], stroke);
                        p.line_segment([pos2(mx, b.y), b], stroke);
                        p.text(
                            b,
                            egui::Align2::RIGHT_CENTER,
                            "►",
                            theme::mono(),
                            stroke.color,
                        );
                    }
                }
                let pointer = ui.ctx().pointer_interact_pos();
                let hit = |pos: egui::Pos2| {
                    self.graph
                        .iter()
                        .position(|n| node_rect(n).expand(2.0).contains(pos))
                };
                for (i, n) in self.graph.iter().enumerate() {
                    let r = node_rect(n);
                    let resp =
                        ui.interact(r, ui.scope_id().with(("node", i)), Sense::click_and_drag());
                    // Drag a let/param/uv onto another node to connect it.
                    let can_source = n.kind != Some(StmtKind::Out);
                    if can_source && resp.drag_started() {
                        self.drag_from = Some(i);
                    }
                    if self.drag_from == Some(i) {
                        if let Some(pos) = pointer {
                            p.line_segment([r.right_center(), pos], Stroke::new(1.0, ACCENT));
                        }
                        if resp.drag_stopped() {
                            self.drag_from = None;
                            if let Some(t) = pointer.and_then(hit)
                                && t != i
                            {
                                wire = Some(Wire::Connect { from: i, to: t });
                            }
                        }
                    }
                    resp.context_menu(|ui| {
                        if let Some(s) = n.stmt {
                            if ui.button("go to definition").clicked() {
                                clicked = Some(s);
                                ui.close();
                            }
                            for &d in &n.deps {
                                let dep = &self.graph[d];
                                if dep.kind.is_some()
                                    && ui.button(format!("bypass {}", dep.name)).clicked()
                                {
                                    wire = Some(Wire::Bypass { node: d, inside: i });
                                    ui.close();
                                }
                            }
                        }
                    });
                    let is_sel = n.stmt.is_some() && n.stmt == selected;
                    let is_drop = self.drag_from.is_some_and(|f| f != i)
                        && pointer.is_some_and(|q| r.expand(2.0).contains(q));
                    let color = if is_sel || resp.hovered() || is_drop {
                        ACCENT
                    } else {
                        match n.kind {
                            Some(StmtKind::Out) => OK,
                            Some(StmtKind::Param) => WARNING,
                            None => DIM,
                            _ => TEXT,
                        }
                    };
                    p.rect_filled(r.expand(1.0), CornerRadius::ZERO, BG);
                    p.text(
                        r.left_center(),
                        egui::Align2::LEFT_CENTER,
                        n.label(),
                        theme::mono(),
                        color,
                    );
                    if resp.clicked()
                        && let Some(s) = n.stmt
                    {
                        clicked = Some(s);
                    }
                }
            });
        if let Some(s) = clicked {
            self.select_stmt(s);
        }
        if let Some(w) = wire {
            self.wire(w);
        }
    }

    /// Apply a graph wiring edit as a text edit (undo with `u`).
    fn wire(&mut self, w: Wire) {
        self.flush();
        let file = &self.doc.compiled.file;
        let name = |i: usize| self.graph[i].name.clone();
        let result = match w {
            Wire::Connect { from, to } => match self.graph[to].stmt {
                Some(s) => wiring::connect(file, &name(from), s)
                    .map(|e| (e, format!("connected {} → {}", name(from), name(to)))),
                None => Err("`uv` has no inputs".into()),
            },
            Wire::Bypass { node, inside } => match self.graph[inside].stmt {
                Some(s) => wiring::bypass(&self.doc.text, file, &name(node), s)
                    .map(|e| (e, format!("bypassed {} in {}", name(node), name(inside)))),
                None => Err("nothing to bypass".into()),
            },
        };
        match result {
            Ok((edits, msg)) => {
                let new = wiring::apply(&self.doc.text, edits);
                self.replace_text(new);
                self.message = Some((format!("{msg} · u to undo"), OK));
            }
            Err(e) => self.message = Some((e, WARNING)),
        }
    }

    /// Replace the whole buffer as one undoable edit.
    fn replace_text(&mut self, text: String) {
        if text == self.doc.text {
            return;
        }
        self.checkpoint();
        self.doc.text = text;
        self.cursor = self.cursor.min(self.doc.text.len());
        while !self.doc.text.is_char_boundary(self.cursor) {
            self.cursor -= 1;
        }
        self.doc.changed();
        self.after_compile();
    }

    /// Remember the current text for `u` (param, wiring and fmt edits).
    fn checkpoint(&mut self) {
        if self.history.last() != Some(&self.doc.text) {
            self.history.push(self.doc.text.clone());
            if self.history.len() > 200 {
                self.history.remove(0);
            }
        }
    }

    fn undo(&mut self) {
        self.flush();
        match self.history.pop() {
            Some(text) => {
                self.doc.text = text;
                self.cursor = self.cursor.min(self.doc.text.len());
                while !self.doc.text.is_char_boundary(self.cursor) {
                    self.cursor -= 1;
                }
                self.doc.changed();
                self.after_compile();
                self.message = Some(("undone".into(), DIM));
            }
            None => {
                self.message = Some((
                    "nothing to undo (in INSERT, Ctrl+Z undoes typing)".into(),
                    DIM,
                ))
            }
        }
    }

    fn preview_pane(&mut self, ui: &mut Ui) {
        let tabs_h = theme::row_height(ui) + 4.0;
        let avail = ui.available_rect_before_wrap();
        let side = (avail.width()).min(avail.height() - tabs_h).max(16.0);
        let img = Rect::from_min_size(
            pos2(avail.center().x - side / 2.0, avail.top()),
            vec2(side, side),
        );
        let p = ui.painter_at(avail);
        p.rect_filled(img, CornerRadius::ZERO, theme::PANEL);
        if let Some(t) = &self.texture {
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
                "baking…",
                theme::mono(),
                DIM,
            );
        }
        let stale = self.doc.compiled.has_errors()
            || self
                .last
                .as_ref()
                .is_some_and(|l| l.generation != self.doc.generation);
        if stale && self.texture.is_some() {
            let msg = if self.doc.compiled.has_errors() {
                " errors · showing last good bake "
            } else {
                " baking… "
            };
            let g = p.layout_no_wrap(msg.into(), theme::mono(), BG);
            let r = Rect::from_min_size(img.left_top() + vec2(4.0, 4.0), g.size());
            p.rect_filled(
                r,
                CornerRadius::ZERO,
                if self.doc.compiled.has_errors() {
                    ERROR
                } else {
                    DIM
                },
            );
            p.galley(r.min, g, BG);
        }
        // Output tabs: [1]height [2]normal …
        ui.scope_builder(
            egui::UiBuilder::new().max_rect(Rect::from_min_size(
                pos2(avail.left(), img.bottom() + 2.0),
                vec2(avail.width(), tabs_h),
            )),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (i, (name, _)) in self.output_names().iter().enumerate() {
                        let color = if i == self.output { ACCENT } else { DIM };
                        let text = egui::RichText::new(format!("[{}]{name}", i + 1)).color(color);
                        if ui
                            .add(egui::Label::new(text).sense(Sense::click()))
                            .clicked()
                        {
                            self.set_output(i);
                        }
                    }
                });
            },
        );
    }

    fn params_pane(&mut self, ui: &mut Ui) {
        if self.doc.compiled.params.is_empty() {
            if self.good_params.is_empty() || !self.doc.compiled.has_errors() {
                ui.colored_label(DIM, "no params (declare one: param k = 0.5 in 0.0..1.0)");
            } else {
                ui.colored_label(DIM, "fix the parse error to edit params");
                for p in &self.good_params {
                    ui.colored_label(
                        DIM,
                        format!(" {}  {}", p.name, doc::format_param(p.value, p.ty)),
                    );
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
        let mut change: Option<(usize, f64)> = None;
        let mut start_drag = false;
        let mut select = None;
        egui::ScrollArea::vertical()
            .id_salt("params-scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, p) in self.doc.compiled.params.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let sel = i == self.param;
                        let head = format!("{}{:<name_w$}", if sel { "▸" } else { " " }, p.name);
                        let label = ui.add(
                            egui::Label::new(egui::RichText::new(head).color(if sel {
                                ACCENT
                            } else {
                                TEXT
                            }))
                            .sense(Sense::click()),
                        );
                        if label.clicked() {
                            select = Some(i);
                        }
                        ui.colored_label(TEXT, format!("{:>8}", doc::format_param(p.value, p.ty)));
                        let (lo, hi) = ranges[i];
                        let mut v = p.value;
                        let ty = if p.ty == Type::Int { "int" } else { "f32" };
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
                            change = Some((i, v));
                        }
                        if r.clicked() || r.drag_started() {
                            select = Some(i);
                            start_drag = true;
                        }
                        ui.colored_label(DIM, ty);
                    });
                }
            });
        if let Some(i) = select {
            self.param = i;
        }
        if start_drag {
            self.flush();
            self.checkpoint();
        }
        if let Some((i, v)) = change {
            self.flush();
            if !start_drag && !ui.ctx().input(|i| i.pointer.any_down()) {
                self.checkpoint();
            }
            self.param = i;
            if self.doc.set_param(i, v) {
                self.after_compile();
            }
        }
    }

    fn diagnostics_pane(&mut self, ui: &mut Ui) {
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
                if !self.log.is_empty() {
                    ui.add_space(4.0);
                    for l in &self.log {
                        ui.colored_label(DIM, l);
                    }
                }
            });
        if let Some(at) = jump {
            self.cursor = at;
            self.jump = Some(doc::byte_to_char(&self.doc.text, at));
            self.insert = true;
        }
    }

    fn status_line(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        let rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, theme::PANEL);
        ui.horizontal_centered(|ui| {
            if let Overlay::Command(input) = &mut self.overlay {
                ui.colored_label(ACCENT, ":");
                let id = Id::unique("isoline-cmdline");
                let r = ui.add(
                    egui::TextEdit::singleline(input)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
                r.request_focus();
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
            match &self.last {
                Some(l) => {
                    ui.colored_label(TEXT, format!("{} {}", l.backend.name(), fmt_ms(l.elapsed)))
                }
                None => ui.colored_label(DIM, self.backend.name()),
            };
            sep(ui);
            ui.colored_label(TEXT, format!("{}²", self.doc.size));
            sep(ui);
            ui.colored_label(
                DIM,
                format!("tile {0}×{0} · {1}", self.tile, self.channel.name()),
            );
            sep(ui);
            let (ln, col) = doc::line_col(&self.doc.text, self.cursor);
            ui.colored_label(TEXT, format!("ln {ln}, col {col}"));
            sep(ui);
            match &self.message {
                Some((m, color)) => ui.colored_label(*color, m),
                None => ui.colored_label(DIM, ":help"),
            };
        });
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
                    .frame(
                        egui::Frame::NONE
                            .fill(theme::PANEL)
                            .stroke(Stroke::new(1.0, ACCENT))
                            .inner_margin(8.0),
                    )
                    .show(ctx, |ui| {
                        ui.set_width(520.0);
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
                        ui.colored_label(BORDER, "─".repeat(64));
                        if ui.input(|i| i.key_pressed(Key::ArrowDown)) {
                            *selected = (*selected + 1).min(matches.len().saturating_sub(1));
                        }
                        if ui.input(|i| i.key_pressed(Key::ArrowUp)) {
                            *selected = selected.saturating_sub(1);
                        }
                        *selected = (*selected).min(matches.len().saturating_sub(1));
                        for (i, (c, d)) in matches.iter().enumerate() {
                            let sel = i == *selected;
                            let text = egui::RichText::new(format!(
                                "{}:{c:<14} {d}",
                                if sel { "▸" } else { " " }
                            ))
                            .color(if sel { ACCENT } else { TEXT });
                            if ui
                                .add(egui::Label::new(text).sense(Sense::click()))
                                .clicked()
                            {
                                run = Some(c.to_string());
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
                    .frame(
                        egui::Frame::NONE
                            .fill(theme::PANEL)
                            .stroke(Stroke::new(1.0, ACCENT))
                            .inner_margin(12.0),
                    )
                    .show(ctx, |ui| {
                        ui.colored_label(ACCENT, "isoline editor");
                        ui.colored_label(BORDER, "─".repeat(60));
                        for (k, d) in HELP {
                            ui.horizontal(|ui| {
                                ui.colored_label(ACCENT, format!("{k:<14}"));
                                ui.colored_label(TEXT, *d);
                            });
                        }
                        ui.colored_label(BORDER, "─".repeat(60));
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

const HELP: &[(&str, &str)] = &[
    ("i / Enter", "edit text (INSERT)"),
    ("Esc", "back to NORMAL"),
    (":", "command line"),
    ("Ctrl+P", "command palette"),
    ("Ctrl+S", "save"),
    ("F5", "bake to disk (:bake)"),
    ("1–9", "select output"),
    ("t", "cycle tile view 1×1 / 2×2 / 3×3"),
    ("c", "cycle channel rgb / r / g / b / a"),
    ("j / k", "select param"),
    ("h / l", "decrease / increase param (H / L ×10)"),
    ("gg / G", "first / last param"),
    ("Space", "force re-bake"),
    ("u / Ctrl+Z", "undo a param, wiring or fmt edit"),
    (
        "drag node",
        "graph: connect it as another node's source input",
    ),
    ("right-click", "graph: go to definition / bypass an input"),
    (":w [FILE]", "save"),
    (":e FILE", "open"),
    (":q  :wq", "quit"),
    (
        ":bake [N]",
        "bake every output (same path as `isoline build`)",
    ),
    (":size N", "preview size"),
    (":backend X", "preview backend: cpu | gpu"),
    (":tile N", "tile view 1 | 2 | 3"),
];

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

/// Syntax-coloured layout of the code, with diagnostics underlined.
fn code_layout(text: &str, diags: &[(std::ops::Range<usize>, Severity, String)]) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    // Split classified spans further at diagnostic boundaries.
    let mut cuts: Vec<usize> = diags
        .iter()
        .flat_map(|(r, _, _)| [r.start, r.end])
        .collect();
    cuts.sort_unstable();
    for (range, class) in classify(text) {
        let color = match class {
            Class::Keyword => ACCENT,
            Class::Number => OK,
            Class::Color => WARNING,
            Class::Comment => DIM,
            Class::Builtin => Color32::from_rgb(0xe4, 0xe4, 0xe4),
            Class::Punct => Color32::from_rgb(0x9a, 0x9a, 0x9a),
            Class::Text => TEXT,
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
            job.append(&text[at..end], 0.0, f);
            at = end;
        }
    }
    job
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) && !self.allow_close && self.doc.dirty() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.message = Some(("unsaved changes: :w to save, :q! to discard".into(), ERROR));
        }
        self.receive();
        if let Some(t) = self.pending
            && t.elapsed() >= DEBOUNCE
        {
            self.flush();
        } else if let Some(t) = self.pending {
            ctx.request_repaint_after(DEBOUNCE.saturating_sub(t.elapsed()));
        }
        self.update_texture(&ctx);
        if self.bake_job.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        ctx.send_viewport_cmd(ViewportCommand::Title(format!(
            "isoline — {}{}",
            self.doc.name(),
            if self.doc.dirty() { " [+]" } else { "" }
        )));
        self.handle_keys(&ctx);
        if !self.insert && matches!(self.overlay, Overlay::None) {
            // Make sure NORMAL-mode keys never reach the text field.
            ctx.memory_mut(|m| m.surrender_focus(Id::unique(CODE_ID)));
        }

        let full = ui.max_rect();
        ui.painter().rect_filled(full, CornerRadius::ZERO, BG);
        let status_h = theme::row_height(ui) + 6.0;
        let body = full.with_max_y(full.bottom() - status_h);
        let status = full.with_min_y(body.bottom());
        let split_x = body.left() + (body.width() * 0.56).round();
        let left = body.with_max_x(split_x);
        let right = body.with_min_x(split_x);
        let code_h = (left.height() * 0.66).round();
        let code = left.with_max_y(left.top() + code_h);
        let graph_r = left.with_min_y(code.bottom());
        let preview_h = right.width().min(right.height() * 0.62) + theme::row_height(ui) * 2.0;
        let preview_r = right.with_max_y(right.top() + preview_h);
        let params_h = ((self.doc.compiled.params.len().max(1) as f32 + 1.5)
            * (theme::row_height(ui) + 4.0)
            + 16.0)
            .min((right.height() - preview_h) * 0.6);
        let params_r = Rect::from_min_max(
            pos2(right.left(), preview_r.bottom()),
            pos2(right.right(), preview_r.bottom() + params_h),
        );
        let diag_r = right.with_min_y(params_r.bottom());

        let name = self.doc.name();
        let lines = format!("{} lines", self.doc.text.matches('\n').count() + 1);
        let insert = self.insert;
        theme::pane(ui, code, &name, &lines, insert, |ui| self.code_pane(ui));
        theme::pane(ui, graph_r, "graph", "", false, |ui| self.graph_pane(ui));
        let out_name = self
            .output_names()
            .get(self.output)
            .map_or(String::new(), |(n, _)| n.clone());
        let info = format!("{}² · tile {}×{}", self.doc.size, self.tile, self.tile);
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
        let mut status_ui = ui.new_child(egui::UiBuilder::new().max_rect(status));
        self.status_line(&mut status_ui, &ctx);
        self.overlays(&ctx);
    }
}
