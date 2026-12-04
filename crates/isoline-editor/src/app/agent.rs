//! The live session in the running editor (#104, #122): `App` as a
//! [`Host`] for external programs (a script, an agent, …), the requests
//! served on the UI thread, the events diff, the marks and toasts drawn in
//! the session colour, and the status bar's indicator with its allow edits /
//! read-only / off toggle.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use egui::text::{CCursor, CCursorRange};
use egui::{Id, Rect, Sense, Stroke, StrokeKind, Ui, ViewportCommand, vec2};
use isoline_cli::cmd::graph::model::{self, spec_name};
use isoline_session::{Error, Permission, Reply, Request};
use serde_json::{Value, json};

use super::{App, CODE_ID, NO_OUTPUTS, Overlay};
use crate::bakeinfo;
use crate::canvas::{self, Expand, Hit};
use crate::doc;
use crate::reload;
use crate::session::{self, Freshness, Host, Observed, Target};
use crate::theme::{self, AGENT, DIM, WARNING};

/// How long a toast stays up.
const TOAST: Duration = Duration::from_secs(5);

impl App {
    /// Listen for external programs with the saved permission.
    pub(super) fn start_agent(&mut self, storage: Option<&dyn eframe::Storage>) {
        let perm = storage
            .and_then(|s| s.get_string(session::STORAGE_KEY))
            .and_then(|s| Permission::parse(&s))
            .unwrap_or_default();
        let wake = self.wake();
        self.agent.start(perm, self.doc.path.as_deref(), wake);
    }

    fn wake(&self) -> Arc<dyn Fn() + Send + Sync> {
        let ctx = self.egui_ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }

    /// Run the requests that arrived since the last frame, and answer the
    /// snapshots whose bake came in.
    pub(super) fn serve_agent(&mut self) {
        let pending = self.agent.take_pending();
        if pending.is_empty() && self.agent.waiting().is_none() {
            return;
        }
        let mut agent = std::mem::take(&mut self.agent);
        for p in pending {
            agent.serve(self, p);
        }
        agent.tick(self);
        self.agent = agent;
    }

    /// End of frame: the events diff, screenshots, toasts and mark timers.
    pub(super) fn agent_frame_end(&mut self, ctx: &egui::Context) {
        let obs = Host::observed(self);
        self.agent.observe(obs);
        self.agent.expire();
        if self.agent.marks.iter().any(|m| m.until.is_some()) {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.toasts.retain(|(_, t)| t.elapsed() < TOAST);
        if !self.toasts.is_empty() {
            // Above the status line, inset like a pane's content.
            let row = ctx.fonts_mut(|f| f.row_height(&theme::mono()));
            let status_h = row + 2.0 * theme::STATUS_PAD_Y;
            let bottom = ctx.content_rect().max
                - vec2(theme::PAD_PANE * 2.0, status_h + theme::PAD_PANE * 2.0);
            egui::Area::new(Id::unique("isoline-agent-toasts"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::RIGHT_BOTTOM)
                .fixed_pos(bottom)
                .interactable(false)
                .show(ctx, |ui| {
                    ui.spacing_mut().item_spacing.y = theme::GAP_S;
                    for (t, _) in &self.toasts {
                        theme::popup_frame(AGENT).show(ui, |ui| {
                            // `NAME: text`, named by the session.
                            ui.colored_label(AGENT, t);
                        });
                    }
                });
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn selected_names(&self) -> Vec<String> {
        let sel: Vec<&canvas::NodeKey> = self.canvas.selected().collect();
        let mut out: Vec<String> = self
            .graph
            .nodes
            .iter()
            .filter(|n| sel.contains(&&canvas::key(n)))
            .map(|n| spec_name(&self.graph, n))
            .collect();
        out.sort();
        out
    }

    /// The pane that has the keyboard.
    fn focus(&self) -> &'static str {
        match self.overlay {
            Overlay::Command(_) => return "command",
            Overlay::Palette { .. } => return "palette",
            Overlay::Help => return "help",
            Overlay::None => {}
        }
        if self.insert {
            return match &self.node_edit {
                Some(ne) if !ne.paused => "node_editor",
                _ => "code",
            };
        }
        if self.param_typing.is_some() || self.param_picker.is_some() {
            "params"
        } else {
            "canvas"
        }
    }

    /// The code pane's selection as file bytes `(secondary, primary)`.
    fn code_selection(&self) -> Option<(usize, usize)> {
        let st = egui::text_edit::TextEditState::load(&self.egui_ctx, Id::unique(CODE_ID))?;
        let r = st.cursor.char_range()?;
        Some((
            doc::char_to_byte(&self.doc.text, r.secondary.index.into()),
            doc::char_to_byte(&self.doc.text, r.primary.index.into()),
        ))
    }

    /// Graph node `spec` names, as `isoline graph` finds it.
    fn node(&self, spec: &str) -> Result<usize, Error> {
        model::find(&self.graph, spec).map_err(Error::not_found)
    }

    fn nodes(&self, specs: &[String]) -> Result<Vec<usize>, Error> {
        if specs.is_empty() {
            return Err(Error::usage("name at least one node"));
        }
        specs.iter().map(|s| self.node(s)).collect()
    }

    /// Refuse a control that would take the keyboard from the user.
    fn not_typing(&self, what: &str) -> Result<(), Error> {
        if self.insert {
            Err(Error::new(
                "conflict",
                format!("the user is typing (INSERT): `{what}` would take their keyboard"),
            ))
        } else {
            Ok(())
        }
    }

    // ---- drawing ----------------------------------------------------------

    /// Outline the marked nodes, with their captions (#104).
    pub(super) fn paint_node_marks(&self, ui: &Ui, clip: Rect) {
        if self.agent.marks.is_empty() {
            return;
        }
        let painter = ui.painter_at(clip);
        for m in &self.agent.marks {
            let Target::Nodes(names) = &m.target else {
                continue;
            };
            let mut first = true;
            for name in names {
                let Ok(i) = model::find(&self.graph, name) else {
                    continue;
                };
                let Some(r) = self.screen.get(i) else {
                    continue;
                };
                // Outside the code cursor's ring (#163), which takes the
                // small gap around the node, and around the subtitle under
                // it rather than through it (#142); a small gap between the
                // outline and its caption (#156).
                let sub = isoline_edit::graph::subtitle(&self.graph.nodes[i]);
                let z = self.canvas.view.zoom;
                let r = match crate::canvas::subtitle_rect(ui, *r, z, &sub) {
                    Some(s) => r.union(s.expand2(vec2(0.0, theme::GAP_XS))),
                    None => *r,
                };
                let r = r.expand(theme::GAP_M);
                painter.rect_stroke(r, 9.0, Stroke::new(2.0, AGENT), StrokeKind::Outside);
                if first {
                    painter.text(
                        r.left_top() - vec2(0.0, theme::GAP_S + 2.0),
                        egui::Align2::LEFT_BOTTOM,
                        m.caption(),
                        theme::mono(),
                        AGENT,
                    );
                }
                first = false;
            }
        }
    }

    /// The marked code ranges, as bytes, with their captions.
    pub(super) fn code_marks(&self) -> Vec<(Range<usize>, String)> {
        self.agent
            .marks
            .iter()
            .filter_map(|m| match m.target {
                Target::Code { from, to } => {
                    let a = doc::byte_at(&self.doc.text, from.0, from.1);
                    let b = doc::byte_at(&self.doc.text, to.0, to.1).max(a);
                    Some((a..b, m.caption()))
                }
                Target::Nodes(_) => None,
            })
            .collect()
    }

    /// The status bar's session indicator: whether an external program is
    /// connected and what it may do; a click switches allow edits →
    /// read-only → off.
    pub(super) fn agent_status(&mut self, ui: &mut Ui) {
        let perm = self.agent.perm;
        let on = self.agent.connected() && perm != Permission::Off;
        let (text, color) = match perm {
            Permission::Edit => ("external: edits", if on { AGENT } else { DIM }),
            Permission::ReadOnly => ("external: read-only", if on { WARNING } else { DIM }),
            Permission::Off => ("external: off", DIM),
        };
        let dot = if on { "● " } else { "○ " };
        let mut tip = match perm {
            Permission::Edit => {
                "External programs (a script, an agent, …) may look, point things out, drive the view and make live edits (each one undo step, labelled \"external: …\" or with the caller's --as name)."
                    .to_string()
            }
            Permission::ReadOnly => {
                "External programs may look (state, events, snapshots) but not edit or drive the editor."
                    .to_string()
            }
            Permission::Off => "No session endpoint: `isoline session` can't see this editor.".to_string(),
        };
        if let Some(s) = self.agent.session() {
            tip.push_str(&format!("\nsession {} · {}", s.pid, s.endpoint));
        }
        if let Some(e) = &self.agent.error {
            tip.push_str(&format!("\ncan't listen: {e}"));
        }
        tip.push_str("\nClick: allow edits → read-only → off");
        let r = ui
            .add(
                egui::Label::new(egui::RichText::new(format!("{dot}{text}")).color(color))
                    .sense(Sense::click()),
            )
            .on_hover_text(tip);
        if r.clicked() {
            let next = perm.next();
            let wake = self.wake();
            let file = self.doc.path.clone();
            self.agent.set_permission(next, file.as_deref(), wake);
            self.message = Some((
                match next {
                    Permission::Edit => {
                        "external programs may edit (every change is one undo step)"
                    }
                    Permission::ReadOnly => "external programs are read-only",
                    Permission::Off => "external access off",
                }
                .into(),
                DIM,
            ));
        }
    }
}

/// Write the part `rect` (points) of `img` as a PNG at `out`.
fn save_crop(img: &egui::ColorImage, rect: Rect, ppp: f32, out: &Path) -> Reply {
    let [w, h] = img.size;
    let x0 = ((rect.left() * ppp).round().max(0.0) as usize).min(w);
    let y0 = ((rect.top() * ppp).round().max(0.0) as usize).min(h);
    let x1 = ((rect.right() * ppp).round().max(0.0) as usize).clamp(x0, w);
    let y1 = ((rect.bottom() * ppp).round().max(0.0) as usize).clamp(y0, h);
    let (cw, ch) = (x1 - x0, y1 - y0);
    if cw == 0 || ch == 0 {
        return Err(Error::new("failed", "the canvas is not on screen"));
    }
    let mut data = Vec::with_capacity(cw * ch * 4);
    for y in y0..y1 {
        for p in &img.pixels[y * w + x0..y * w + x1] {
            data.extend_from_slice(&p.to_srgba_unmultiplied());
        }
    }
    write_png(out, cw as u32, ch as u32, &data)
}

fn write_png(out: &Path, w: u32, h: u32, rgba: &[u8]) -> Reply {
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut wr = enc
            .write_header()
            .map_err(|e| Error::new("failed", format!("png: {e}")))?;
        wr.write_image_data(rgba)
            .map_err(|e| Error::new("failed", format!("png: {e}")))?;
    }
    written(out, &bytes, w, h)
}

fn written(out: &Path, bytes: &[u8], w: u32, h: u32) -> Reply {
    if let Some(d) = out.parent()
        && !d.as_os_str().is_empty()
    {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(out, bytes)
        .map_err(|e| Error::new("failed", format!("{}: {e}", out.display())))?;
    Ok(json!({"path": out.to_string_lossy(), "width": w, "height": h}))
}

/// The code mark underlines and captions in a code view (#104).
pub(super) fn paint_code_marks(
    ui: &Ui,
    out: &egui::text_edit::TextEditOutput,
    text: &str,
    marks: &[(Range<usize>, String)],
) {
    if marks.is_empty() {
        return;
    }
    let painter = ui.painter_at(out.response.response.rect);
    let at = |b: usize| {
        let c = CCursor::new(doc::byte_to_char(text, b.min(text.len())));
        out.galley
            .pos_from_cursor(c)
            .translate(out.galley_pos.to_vec2())
    };
    for (r, caption) in marks {
        if r.start > text.len() {
            continue;
        }
        // One underline per line of the range.
        let mut start = r.start;
        loop {
            let eol = text[start..]
                .find('\n')
                .map_or(text.len(), |i| start + i)
                .min(r.end.max(start));
            let (a, b) = (at(start), at(eol.max(start)));
            let right = if eol > start {
                b.left()
            } else {
                a.left() + 8.0
            };
            painter.line_segment(
                [a.left_bottom(), egui::pos2(right, a.bottom())],
                Stroke::new(2.0, AGENT),
            );
            if eol >= r.end || eol >= text.len() {
                break;
            }
            start = eol + 1;
        }
        if !caption.is_empty() {
            let line_end = text[r.start..]
                .find('\n')
                .map_or(text.len(), |i| r.start + i);
            let p = at(line_end);
            painter.text(
                p.right_top() + vec2(theme::char_width(ui) * 3.0, 0.0),
                egui::Align2::LEFT_TOP,
                format!("◂ {caption}"),
                theme::mono(),
                AGENT,
            );
        }
    }
}

impl Host for App {
    fn buffer(&self) -> (&str, Option<&Path>) {
        (&self.doc.text, self.doc.path.as_deref())
    }

    fn observed(&self) -> Observed {
        Observed {
            selection: self.selected_names(),
            mode: if self.insert { "insert" } else { "normal" },
            focus: self.focus(),
            text_hash: session::hash(&self.doc.text),
            label: self.history.label().map(str::to_string),
        }
    }

    fn freshness(&self) -> Freshness {
        // Typing waits out the debounce before it compiles: its generation
        // is the next one, on its way.
        let typing = self.pending.is_some();
        let generation = self.doc.generation + u64::from(typing);
        let submitted = (self.submitted != u64::MAX).then_some(self.submitted);
        let baking = typing
            || submitted.is_some_and(|s| s >= self.doc.generation && self.finished < Some(s));
        let why = if self.no_outputs() {
            Some(NO_OUTPUTS.to_string())
        } else if self.doc.compiled.staged.is_none() || self.doc.compiled.gpu_staged.is_none() {
            Some("the graph does not compile; fix its errors".to_string())
        } else if let Some(e) = &self.bake_error {
            Some(format!("the bake failed: {e}"))
        } else if self.finished == Some(self.doc.generation) {
            Some("the bake was cancelled (:cancel)".to_string())
        } else {
            None
        };
        Freshness {
            generation,
            shown: self.last.as_ref().map(|l| l.generation),
            baking,
            compiling: self.compiling.map(|c| c.since.elapsed().as_secs_f64()),
            why,
        }
    }

    fn typing(&self) -> Option<(usize, usize)> {
        if !self.insert {
            return None;
        }
        if let Some(ne) = &self.node_edit
            && !ne.paused
        {
            // The node editor shows its node's whole region: keep it all.
            return Some((ne.region.start, ne.region.end));
        }
        Some(self.code_selection().unwrap_or((self.cursor, self.cursor)))
    }

    fn agent_edit(&mut self, text: String, label: String) {
        self.flush();
        let old = self.doc.text.clone();
        let sel = self.code_selection();
        let cursor = self.cursor;
        let region = self.node_edit.as_ref().map(|ne| {
            (
                reload::map_offset(&old, &text, ne.region.start),
                reload::map_offset(&old, &text, ne.region.end),
            )
        });
        if let (Some(ne), Some((a, b))) = (&mut self.node_edit, region) {
            ne.region.start = a;
            ne.region.end = b.max(a);
            ne.seen = text.clone();
        }
        self.replace_text_labeled(text, Some(label.clone()));
        let new = &self.doc.text;
        self.cursor = reload::map_offset(&old, new, cursor);
        // Keep the user's code selection on the same text.
        if let Some((s, p)) = sel {
            let id = Id::unique(CODE_ID);
            if let Some(mut st) = egui::text_edit::TextEditState::load(&self.egui_ctx, id) {
                let map = |b: usize| {
                    CCursor::new(doc::byte_to_char(new, reload::map_offset(&old, new, b)))
                };
                st.cursor.set_char_range(Some(CCursorRange {
                    secondary: map(s),
                    primary: map(p),
                    h_pos: None,
                }));
                st.store(&self.egui_ctx, id);
            }
        }
        self.message = Some((format!("{label} · u to undo"), AGENT));
    }

    fn view(&self) -> Value {
        let nodes = &self.graph.nodes;
        let wire = self.canvas.selected_wire().and_then(|w| {
            let f = nodes.iter().find(|n| canvas::key(n) == w.from)?;
            let t = nodes.iter().find(|n| canvas::key(n) == w.to)?;
            Some(json!({
                "from": format!("{}.{}", spec_name(&self.graph, f), f.outputs.get(w.out)?.name),
                "to": format!("{}.{}", spec_name(&self.graph, t), t.inputs.get(w.input)?.name),
            }))
        });
        let hover = self.hover.and_then(|h| {
            let n = nodes.get(h.node())?;
            let mut v = json!({"node": spec_name(&self.graph, n)});
            match h {
                Hit::Input(_, k) => v["input"] = json!(n.inputs.get(k)?.name),
                Hit::Output(_, k) => v["output"] = json!(n.outputs.get(k)?.name),
                Hit::Body(_) => {}
            }
            Some(v)
        });
        let lc = |b: usize| {
            let (l, c) = doc::line_col(&self.doc.text, b);
            json!({"line": l, "col": c})
        };
        let selection = self.code_selection().filter(|(a, b)| a != b).map(|(a, b)| {
            let (a, b) = (a.min(b), a.max(b));
            json!({"from": lc(a), "to": lc(b), "text": &self.doc.text[a..b]})
        });
        let view = self.canvas.view;
        let r = self.canvas_rect;
        let tl = view.to_canvas(r.min, r.min);
        let br = view.to_canvas(r.min, r.max);
        let on_screen: Vec<String> = nodes
            .iter()
            .zip(&self.screen)
            .filter(|(_, s)| s.intersects(r))
            .map(|(n, _)| spec_name(&self.graph, n))
            .collect();
        let outputs: Vec<String> = self.output_names().into_iter().map(|(n, _)| n).collect();
        let diagnostics: Vec<Value> = self
            .doc
            .compiled
            .diagnostics
            .iter()
            .map(|d| {
                let mut v = json!({
                    "severity": if d.is_error() { "error" } else { "warning" },
                    "code": d.code,
                    "message": d.message,
                });
                if let Some(l) = &d.primary {
                    let (line, col) = doc::line_col(&self.doc.text, l.span.start as usize);
                    v["line"] = json!(line);
                    v["col"] = json!(col);
                }
                v
            })
            .collect();
        json!({
            "dirty": self.doc.dirty(),
            "mode": if self.insert { "insert" } else { "normal" },
            "focus": self.focus(),
            "selection": {"nodes": self.selected_names(), "wire": wire},
            "hover": hover,
            "code": {
                "open": self.code_open,
                "cursor": lc(self.cursor),
                "selection": selection,
            },
            "node_editors": self.node_edit.iter().map(|ne| json!({
                "node": ne.key.name,
                "kind": format!("{:?}", ne.kind).to_lowercase(),
                "paused": ne.paused,
            })).collect::<Vec<_>>(),
            "canvas": {
                "zoom": view.zoom,
                "visible": {"x": tl.x, "y": tl.y, "w": br.x - tl.x, "h": br.y - tl.y},
                "on_screen": on_screen,
            },
            "preview": {
                "output": outputs.get(self.output),
                "outputs": outputs,
                // Each output's export settings (#152, #215): whether
                // build, F5 and Export write it, and its own size
                // (`null`: the bake size).
                "exports": self.output_tabs_json(),
                // Why there is no picture to show, when there is none to
                // make (#141).
                "why": self.no_outputs().then_some(NO_OUTPUTS),
                "channel": self.channel.name(),
                "tile": self.tile,
                // `[W, H]` (#148), and W / H.
                "size": [self.doc.size.0, self.doc.size.1],
                "aspect": f64::from(self.doc.size.0) / f64::from(self.doc.size.1.max(1)),
            },
            "diagnostics": diagnostics,
            // The newest edit waits for its GPU shader to compile (#138);
            // the preview shows the last image meanwhile.
            "compiling": self.compiling.map(|c| json!({
                "generation": c.generation,
                "seconds": (c.since.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            })),
            "bake": self.last.as_ref().map(|l| {
                let device = self
                    .gpu_device
                    .as_ref()
                    .filter(|_| l.backend == crate::commands::PreviewBackend::Gpu);
                bakeinfo::bake_json(&bakeinfo::Report {
                    backend: l.backend,
                    generation: l.generation,
                    timing: &l.timing,
                    thumbs: self.thumbs.elapsed,
                    device,
                    slow: self.slow_run,
                    error: self.bake_error.as_deref(),
                })
            }),
        })
    }

    fn control(&mut self, req: &Request) -> Reply {
        match req.cmd.as_str() {
            "select" | "focus" => {
                let specs = if req.cmd == "focus" {
                    req.strs("node")
                } else {
                    req.strs("nodes")
                };
                let idx = self.nodes(&specs)?;
                let keys: Vec<canvas::NodeKey> = idx
                    .iter()
                    .map(|&i| canvas::key(&self.graph.nodes[i]))
                    .collect();
                self.canvas.select_keys(keys.clone());
                if !self.insert
                    && let [i] = idx.as_slice()
                    && let Some(s) = self.graph.nodes[*i].stmt
                {
                    self.select_stmt(s);
                }
                if req.cmd == "focus" {
                    self.canvas.request_frame(keys);
                }
                Ok(json!({"selection": self.selected_names()}))
            }
            "frame" => {
                let keys: Vec<canvas::NodeKey> = match req.str("what").unwrap_or("all") {
                    "all" => Vec::new(),
                    "selection" => {
                        let k: Vec<_> = self.canvas.selected().cloned().collect();
                        if k.is_empty() {
                            return Err(Error::usage("nothing is selected"));
                        }
                        k
                    }
                    w => return Err(Error::usage(format!("frame all or selection, not `{w}`"))),
                };
                self.canvas.request_frame(keys);
                Ok(json!({}))
            }
            "open" => {
                self.not_typing("open")?;
                let spec = req
                    .str("node")
                    .ok_or_else(|| Error::usage("open needs \"node\""))?;
                let i = self.node(spec)?;
                if self.graph.nodes[i].stmt.is_none() {
                    return Err(Error::usage(format!("`{spec}` has no code to open")));
                }
                self.open_node_edit(i, Expand::Code);
                Ok(json!({"open": self.node_edit.is_some()}))
            }
            "preview" => {
                let spec = req
                    .str("output")
                    .ok_or_else(|| Error::usage("preview needs \"output\""))?;
                let name = spec.strip_prefix("out:").unwrap_or(spec);
                let names = self.output_names();
                let i = names.iter().position(|(n, _)| n == name).ok_or_else(|| {
                    Error::not_found(format!(
                        "no output `{name}` (outputs: {}); to show a node's own thumbnail use `isoline graph preview FILE NODE --live`",
                        names.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
                    ))
                })?;
                self.set_output(i);
                Ok(json!({"output": name}))
            }
            "cursor" => {
                self.not_typing("cursor")?;
                let line = req
                    .args
                    .get("line")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| Error::usage("cursor needs \"line\" (and \"col\"), 1-based"))?
                    as usize;
                let col = req.args.get("col").and_then(Value::as_u64).unwrap_or(1) as usize;
                let at = doc::byte_at(&self.doc.text, line, col);
                self.cursor = at;
                self.code_open = true;
                self.jump = Some(doc::byte_to_char(&self.doc.text, at));
                let (l, c) = doc::line_col(&self.doc.text, at);
                Ok(json!({"cursor": {"line": l, "col": c}}))
            }
            "gpu-reset" => {
                self.reset_gpu();
                Ok(json!({"reset": "requested", "generation": self.doc.generation}))
            }
            "mode" => match req.str("mode") {
                Some("insert") => {
                    if !self.insert {
                        self.insert_mode();
                    }
                    Ok(json!({"mode": "insert"}))
                }
                Some("normal") => {
                    if self.insert {
                        // Taking the keyboard back from a typing user: only
                        // when they are not mid-edit in a text field.
                        self.not_typing("mode normal")?;
                    }
                    Ok(json!({"mode": "normal"}))
                }
                _ => Err(Error::usage("mode is normal or insert")),
            },
            "save" => {
                let Some(path) = self.doc.path.clone() else {
                    return Err(Error::new(
                        "no_file",
                        "the buffer has no file yet: the user must save it once (Save As)",
                    ));
                };
                if let Some(theirs) = self.disk.newer(&path)
                    && theirs != self.doc.text
                {
                    return Err(Error::new(
                        "conflict",
                        format!(
                            "{} changed on disk since the editor read it; nothing was saved (the user decides which to keep)",
                            path.display()
                        ),
                    ));
                }
                self.write_by(None, req.actor());
                if self.doc.dirty() {
                    let why = self.message.as_ref().map_or("", |m| m.0.as_str());
                    return Err(Error::new("io", format!("the save failed: {why}")));
                }
                Ok(json!({
                    "file": path.to_string_lossy(),
                    "saved": true,
                    "message": self.message.as_ref().map(|m| m.0.clone()),
                }))
            }
            other => Err(Error::new(
                "unknown_command",
                format!("unknown command `{other}`"),
            )),
        }
    }

    fn snapshot(
        &mut self,
        req: &Request,
        out: PathBuf,
        extra: Value,
        reply: &Sender<Reply>,
    ) -> Option<Reply> {
        let with = move |r: Reply| {
            r.map(|mut v| {
                if let (Value::Object(o), Value::Object(e)) = (&mut v, &extra) {
                    for (k, x) in e {
                        o.insert(k.clone(), x.clone());
                    }
                }
                v
            })
        };
        let what = req.str("what").unwrap_or("preview");
        Some(with(match what {
            "preview" => {
                let Some(last) = &self.last else {
                    return Some(Err(Error::new("failed", "nothing is baked yet")));
                };
                let names = self.output_names();
                let Some((name, _)) = names.get(self.output) else {
                    return Some(Err(Error::new("failed", "the graph has no outputs")));
                };
                match last.baked.output(name).or(last.baked.outputs.first()) {
                    Some(o) => isoline_io::encode::encode_png(&last.baked, o, 8)
                        .map_err(|e| Error::new("failed", e.0))
                        .and_then(|b| written(&out, &b, last.baked.width, last.baked.height))
                        .map(|mut v| {
                            v["output"] = json!(name);
                            v
                        }),
                    None => Err(Error::new("failed", "the output is not baked yet")),
                }
            }
            "node" => {
                let Some(spec) = req.str("node") else {
                    return Some(Err(Error::usage(
                        "name the node: a `node` snapshot needs `node` (`isoline session snapshot node NAME`)",
                    )));
                };
                let i = match self.node(spec) {
                    Ok(i) => i,
                    Err(e) => return Some(Err(e)),
                };
                let key = crate::thumbs::node_key(&self.graph.nodes[i]);
                let found = self.thumbs.last.as_ref().and_then(|b| {
                    let o = b.outputs.iter().find(|o| Some(&o.name) == key.as_ref())?;
                    Some((b, o))
                });
                match found {
                    Some((b, o)) => {
                        written_rgba(&out, b.width, b.height, &crate::thumbs::rgba(b, o))
                    }
                    None => Err(Error::not_found(format!(
                        "`{spec}` has no thumbnail; show one with `isoline graph preview FILE {spec} --live`"
                    ))),
                }
            }
            "canvas" => {
                if self
                    .egui_ctx
                    .input(|i| i.viewport().minimized == Some(true))
                {
                    return Some(Err(Error::new(
                        "failed",
                        "the editor is minimized, so the canvas can't be captured (preview and node snapshots still work)",
                    )));
                }
                // The window's next frame comes back as an image (eframe
                // paints it even while covered); the canvas pane is cut out
                // of it.
                let (rect, ppp) = (self.canvas_rect, self.egui_ctx.pixels_per_point());
                let reply = reply.clone();
                let cb = egui::ScreenshotCallback::new(move |img| {
                    let _ = reply.send(with(save_crop(&img, rect, ppp, &out)));
                });
                self.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Screenshot(cb));
                self.egui_ctx.request_repaint();
                return None;
            }
            w => Err(Error::usage(format!(
                "snapshot preview, canvas or node, not `{w}`"
            ))),
        }))
    }

    fn toast(&mut self, text: &str) {
        self.toasts.push((text.to_string(), Instant::now()));
        self.egui_ctx.request_repaint();
    }
}

fn written_rgba(out: &Path, w: u32, h: u32, rgba: &[u8]) -> Reply {
    write_png(out, w, h, rgba)
}
