//! File → Export… (#64): the dialog's settings, how they map onto
//! `isoline build`, and the `[[target]]` that "remember settings" writes to
//! `isoline.toml`. The export runs `isoline_cli::cmd::build` itself (as
//! `:bake` does), so a file written here and one written by `isoline build`
//! are the same bytes. The dialog is drawn in `App`.

use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use egui::Key;
use isoline_cli::cmd::build::{self, Backend, BuildArgs, OutputSpec, Target};
use isoline_core::Type;
use isoline_io::{Format, MANIFEST_NAME, Manifest, default_bits, output_file_name};
use isoline_lang::outputs::{OutSettings, scaled};

/// The size presets: the longer side, at the dialog's aspect (at 1:1, the
/// square sizes). Any other size is typed.
pub const SIZES: [u32; 5] = [256, 512, 1024, 2048, 4096];
/// The aspect presets, W:H (#148).
pub const ASPECTS: [(u32, u32); 7] = [(1, 1), (2, 1), (1, 2), (4, 3), (3, 4), (16, 9), (9, 16)];
/// The largest side `isoline build` takes.
const MAX_SIDE: u32 = 16384;
/// The export multipliers offered (#215); any other factor is typed.
pub const SCALES: [(f64, &str); 5] = [
    (0.25, "×¼"),
    (0.5, "×½"),
    (1.0, "×1"),
    (2.0, "×2"),
    (4.0, "×4"),
];
/// The backends, in the dialog's order.
pub const BACKENDS: [Backend; 3] = [Backend::Cpu, Backend::Gpu, Backend::Auto];
pub const FORMATS: [Format; 2] = [Format::Png, Format::Exr];

/// The bit depths a format takes (`--bits`): 8 or 16 for PNG, 16 or 32 for EXR.
pub fn bit_choices(f: Format) -> [u8; 2] {
    match f {
        Format::Png => [8, 16],
        Format::Exr => [16, 32],
    }
}

/// A multiplier as the dialog shows it: `1`, `0.5`, `2`, `0.333`.
pub fn scale_text(v: f64) -> String {
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `1024` for a square size, else `1024x512`.
pub fn size_text(size: (u32, u32)) -> String {
    if size.0 == size.1 {
        size.0.to_string()
    } else {
        format!("{}x{}", size.0, size.1)
    }
}

/// One `out` of the graph and how it is written.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub name: String,
    pub ty: Type,
    /// Exported (its checkbox).
    pub on: bool,
    pub format: Format,
    pub bits: u8,
    /// The file name, relative to the folder.
    pub file: String,
    /// Its own size (#215); `None` is the dialog's size.
    pub size: Option<(u32, u32)>,
    /// What the graph says (`#[export]`, `#[size]`, #152): where the row
    /// starts, and what "remember settings" need not write.
    pub graph_on: bool,
    pub graph_size: Option<(u32, u32)>,
}

/// The graph's settings for output `name` (exported, its own size).
fn graph_of(graph: &[OutSettings], name: &str) -> (bool, Option<(u32, u32)>) {
    graph
        .iter()
        .find(|o| o.name == name)
        .map_or((true, None), |o| (o.export, o.size))
}

impl Row {
    /// A row with the CLI's defaults: PNG at the type's bit depth, named
    /// `<graph>_<out>.png`, exported and sized as the graph says.
    fn new(stem: &str, name: &str, ty: Type, graph: &[OutSettings]) -> Row {
        let (on, size) = graph_of(graph, name);
        Row {
            name: name.to_string(),
            ty,
            on,
            format: Format::Png,
            bits: default_bits(Format::Png, ty),
            file: output_file_name(stem, name, Format::Png),
            size,
            graph_on: on,
            graph_size: size,
        }
    }

    /// The size it is written at: its own or `base`, times `scale`.
    pub fn export_size(&self, base: (u32, u32), scale: f64) -> (u32, u32) {
        scaled(self.size.unwrap_or(base), scale)
    }

    /// Change the format. The bit depth goes back to the format's default
    /// for the type; a default file name follows the format, and a typed
    /// one ending in the old extension gets the new one.
    pub fn set_format(&mut self, stem: &str, f: Format) {
        if f == self.format {
            return;
        }
        let old = self.format;
        self.format = f;
        self.bits = default_bits(f, self.ty);
        if self.file == output_file_name(stem, &self.name, old) {
            self.file = output_file_name(stem, &self.name, f);
        } else if let Some(base) = self.file.strip_suffix(&format!(".{}", old.ext())) {
            self.file = format!("{base}.{}", f.ext());
        }
    }
}

/// Everything the dialog chooses.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The output folder as typed; empty is the graph's folder, and a
    /// relative one is relative to it.
    pub folder: String,
    pub size: (u32, u32),
    /// The export multiplier (#215): every output's size times this.
    pub scale: f64,
    pub backend: Backend,
    pub rows: Vec<Row>,
    /// Write these settings as the graph's `[[target]]` in `isoline.toml`.
    pub remember: bool,
}

impl Settings {
    /// The defaults: the graph's folder, the preview size, the editor's
    /// backend, every output as a PNG at the CLI's bit depth.
    pub fn fresh(
        stem: &str,
        outputs: &[(String, Type)],
        graph: &[OutSettings],
        size: (u32, u32),
        backend: Backend,
    ) -> Settings {
        Settings {
            folder: String::new(),
            size,
            scale: 1.0,
            backend,
            rows: outputs
                .iter()
                .map(|(n, t)| Row::new(stem, n, *t, graph))
                .collect(),
            remember: false,
        }
    }

    /// Start from the graph's manifest target, as `isoline build` resolves
    /// it (defaults merged in).
    /// The manifest's `only` and per-output `size` win over the graph's.
    pub fn from_target(
        stem: &str,
        outputs: &[(String, Type)],
        graph: &[OutSettings],
        t: &Target,
    ) -> Settings {
        let rows = outputs
            .iter()
            .map(|(name, ty)| {
                let (graph_on, graph_size) = graph_of(graph, name);
                let (format, bits) = build::encoding_for(t, name);
                let file = t
                    .outputs
                    .get(name)
                    .and_then(|o| o.file.clone())
                    .unwrap_or_else(|| output_file_name(stem, name, format));
                Row {
                    name: name.clone(),
                    ty: *ty,
                    on: if t.only.is_empty() {
                        graph_on
                    } else {
                        t.only.contains(name)
                    },
                    format,
                    bits: bits
                        .filter(|b| bit_choices(format).contains(b))
                        .unwrap_or_else(|| default_bits(format, *ty)),
                    file,
                    size: t.outputs.get(name).and_then(|o| o.size).or(graph_size),
                    graph_on,
                    graph_size,
                }
            })
            .collect();
        Settings {
            folder: t.out_dir.to_string_lossy().into_owned(),
            size: t.size,
            scale: t.scale,
            backend: t.backend,
            rows,
            remember: true,
        }
    }

    /// Follow the graph's outputs: keep the rows of outputs it still has
    /// (with their type updated), add new ones with the defaults, in the
    /// graph's order. A row's checkbox or size that was the graph's follows
    /// the graph's new one; one changed here stays.
    pub fn sync(&mut self, stem: &str, outputs: &[(String, Type)], graph: &[OutSettings]) {
        let mut old = std::mem::take(&mut self.rows);
        self.rows = outputs
            .iter()
            .map(|(n, ty)| match old.iter().position(|r| &r.name == n) {
                Some(i) => {
                    let mut r = old.swap_remove(i);
                    if r.ty != *ty {
                        r.ty = *ty;
                        r.bits = default_bits(r.format, *ty);
                    }
                    let (on, size) = graph_of(graph, n);
                    if r.on == r.graph_on {
                        r.on = on;
                    }
                    if r.size == r.graph_size {
                        r.size = size;
                    }
                    (r.graph_on, r.graph_size) = (on, size);
                    r
                }
                None => Row::new(stem, n, *ty, graph),
            })
            .collect();
    }

    /// Every checked row's name and the size it is written at.
    pub fn export_sizes(&self) -> Vec<(&str, (u32, u32))> {
        self.rows
            .iter()
            .filter(|r| r.on)
            .map(|r| (r.name.as_str(), r.export_size(self.size, self.scale)))
            .collect()
    }

    /// The graph was renamed (an untitled graph saved): default file names
    /// follow it.
    pub fn restem(&mut self, old: &str, new: &str) {
        for r in &mut self.rows {
            if r.file == output_file_name(old, &r.name, r.format) {
                r.file = output_file_name(new, &r.name, r.format);
            }
        }
    }

    /// Something to export, and file names that are set and distinct.
    pub fn check(&self) -> Result<(), String> {
        let on: Vec<&Row> = self.rows.iter().filter(|r| r.on).collect();
        if on.is_empty() {
            return Err("no outputs selected".into());
        }
        for (i, r) in on.iter().enumerate() {
            if r.file.trim().is_empty() {
                return Err(format!("`{}` has no file name", r.name));
            }
            if let Some(o) = on[..i]
                .iter()
                .find(|o| o.file.trim().eq_ignore_ascii_case(r.file.trim()))
            {
                return Err(format!(
                    "`{}` and `{}` are both written to {}",
                    o.name,
                    r.name,
                    r.file.trim()
                ));
            }
        }
        Ok(())
    }

    /// The folder files go to, for the graph at `graph`.
    pub fn out_dir(&self, graph: &Path) -> PathBuf {
        let dir = graph_dir(graph);
        match self.folder.trim() {
            "" => dir,
            f => dir.join(f),
        }
    }

    /// `isoline build GRAPH --out DIR --size WxH --backend B --force`, with
    /// the manifest the CLI would find (for its `[defaults]`, such as `seed`).
    pub fn build_args(&self, graph: &Path, out_dir: &Path, manifest: Option<&Path>) -> BuildArgs {
        BuildArgs {
            paths: vec![graph.to_path_buf()],
            size: Some(self.size),
            out: Some(out_dir.to_path_buf()),
            backend: Some(self.backend),
            manifest: manifest.map(Path::to_path_buf),
            force: true,
            ..BuildArgs::default()
        }
    }

    /// The per-output choices on the target the CLI resolved: `--only` the
    /// checked outputs (none when they are the ones the graph exports), and
    /// each one's format, bits, file and size as a manifest's
    /// `[target.outputs]` entry gives them; and the multiplier.
    pub fn apply(&self, t: &mut Target) {
        t.scale = self.scale;
        t.only = if self.follows_graph() {
            Vec::new()
        } else {
            self.rows
                .iter()
                .filter(|r| r.on)
                .map(|r| r.name.clone())
                .collect()
        };
        t.outputs = self
            .rows
            .iter()
            .filter(|r| r.on)
            .map(|r| {
                (
                    r.name.clone(),
                    OutputSpec {
                        format: Some(r.format),
                        bits: Some(r.bits),
                        file: Some(r.file.trim().to_string()),
                        size: Some(r.size.unwrap_or(self.size)),
                    },
                )
            })
            .collect();
    }

    /// The checked outputs are those the graph exports (#152).
    pub fn follows_graph(&self) -> bool {
        self.rows.iter().all(|r| r.on == r.graph_on)
    }

    /// The exported files, in output order.
    pub fn files(&self, out_dir: &Path) -> Vec<PathBuf> {
        self.rows
            .iter()
            .filter(|r| r.on)
            .map(|r| out_dir.join(r.file.trim()))
            .collect()
    }
}

/// The folder a graph lives in (`.` for a bare file name).
pub fn graph_dir(graph: &Path) -> PathBuf {
    match graph.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

/// An absolute form of `p` (not touching the disk, so no `\\?\` prefix).
pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `p`'s components with `.` dropped and `..` applied; compared without
/// case on Windows.
fn normal(p: &Path) -> Vec<String> {
    isoline_io::manifest::normal_path(p)
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    normal(a) == normal(b)
}

/// `p` relative to `dir`, `/`-separated (`.` for `dir` itself), when it is
/// inside it; else `p` itself, absolute.
pub fn relative(p: &Path, dir: &Path) -> String {
    let (pn, dn) = (normal(p), normal(dir));
    if pn.starts_with(&dn) {
        // The original spelling of the remaining components.
        let abs = absolute(p);
        let parts: Vec<String> = abs
            .components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let rest = &parts[parts.len().saturating_sub(pn.len() - dn.len())..];
        if rest.is_empty() {
            ".".into()
        } else {
            rest.join("/")
        }
    } else {
        absolute(p).to_string_lossy().replace('\\', "/")
    }
}

/// The manifest for a graph: the nearest `isoline.toml` from its folder up
/// (the one `isoline build` finds when run there), if any.
pub fn find_manifest(graph: &Path) -> Option<PathBuf> {
    isoline_io::find_manifest(&absolute(&graph_dir(graph)))
}

/// Where "remember settings" writes: the graph's manifest, else a new
/// `isoline.toml` next to the graph.
pub fn remember_path(graph: &Path) -> PathBuf {
    find_manifest(graph).unwrap_or_else(|| absolute(&graph_dir(graph)).join(MANIFEST_NAME))
}

/// The bake size of `graph`'s target in its `isoline.toml`, if it has one.
pub fn target_size(graph: &Path) -> Option<(u32, u32)> {
    let g = absolute(graph);
    let m = Manifest::load(&find_manifest(&g)?).ok()?;
    existing_target(&m, &g).map(|t| t.size)
}

/// The preview size for opening `graph` with the preview at `now`: a
/// non-square target in the manifest gives its aspect, at the preview's
/// longer side (#148); otherwise the preview stays as it is.
pub fn preview_size_for(graph: Option<&Path>, now: (u32, u32)) -> (u32, u32) {
    match graph.and_then(target_size) {
        Some((w, h)) if w != h => at_aspect(now.0.max(now.1), reduce((w, h))),
        _ => now,
    }
}

/// The graph's target in `m`, resolved by the CLI (defaults merged in).
pub fn existing_target(m: &Manifest, graph: &Path) -> Option<Target> {
    let targets = build::resolve_targets(&BuildArgs::default(), Some(m)).ok()?;
    targets.into_iter().find(|t| same_path(&t.graph, graph))
}

/// Write `s` as the `[[target]]` for `graph` into the manifest `text` (in
/// `dir`), keeping everything else, comments and layout included (#142). An
/// existing target for the graph is updated in place: its size, backend,
/// folder, `only` and per-output settings are set, and its `format`, `bits`
/// and `params` removed (each output names its own encoding, and params are
/// exported with the graph's values). Without one, a target is added.
///
/// Only what differs from what the target would get anyway is written: a
/// size, backend or folder equal to the manifest's `[defaults]` (or
/// `[project] out_dir`, or the CLI's own default) is left out, and so is an
/// output's format, bit depth or file name at its default. `[target.outputs.x]`
/// tables stay tables and dotted keys stay dotted; new output entries take
/// the style of the ones already there.
pub fn remember(
    text: &str,
    dir: &Path,
    graph: &Path,
    s: &Settings,
    out_dir: &Path,
) -> Result<String, String> {
    use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, TableLike, value};
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("{e}"))?;
    let m = Manifest::parse(text, dir).map_err(|e| format!("{e}"))?;
    let d = &m.defaults;
    let size = d.size.map_or((1024, 1024), |s| s.get());
    let backend = d
        .backend
        .as_deref()
        .map(Backend::from_name)
        .unwrap_or_default();
    let format = d
        .format
        .as_deref()
        .and_then(Format::from_name)
        .unwrap_or(Format::Png);
    let folder = dir.join(m.project.out_dir.as_deref().unwrap_or("out"));
    if !doc.contains_key("target") {
        doc.insert("target", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    let targets = doc["target"]
        .as_array_of_tables_mut()
        .ok_or("`target` is not an array of tables ([[target]])")?;
    let at = targets.iter().position(|t| {
        t.get("graph")
            .and_then(Item::as_str)
            .is_some_and(|g| same_path(&dir.join(g), graph))
    });
    let t = match at {
        Some(i) => targets.get_mut(i).expect("found above"),
        None => {
            let mut t = Table::new();
            t["graph"] = value(relative(graph, dir));
            targets.push(t);
            targets.iter_mut().last().expect("just pushed")
        }
    };
    // Set `k` to `v`, or remove it when `v` is `None`; a key already set to
    // the same value keeps its formatting and comment.
    fn put(t: &mut dyn TableLike, k: &str, v: Option<toml_edit::Value>) {
        match v {
            Some(mut v) => match t.get_mut(k) {
                Some(Item::Value(old)) => {
                    let bare = |x: &toml_edit::Value| {
                        let mut x = x.clone();
                        x.decor_mut().clear();
                        x.to_string()
                    };
                    if bare(old) != bare(&v) {
                        *v.decor_mut() = old.decor().clone();
                        *old = v;
                    }
                }
                _ => {
                    t.insert(k, Item::Value(v));
                }
            },
            None => {
                t.remove(k);
            }
        }
    }
    let size_value = if s.size.0 == s.size.1 {
        toml_edit::Value::from(i64::from(s.size.0))
    } else {
        toml_edit::Value::from(size_text(s.size))
    };
    put(t, "size", (s.size != size).then_some(size_value));
    put(
        t,
        "backend",
        (s.backend != backend).then(|| s.backend.name().into()),
    );
    put(
        t,
        "out_dir",
        (!same_path(out_dir, &folder)).then(|| relative(out_dir, dir).into()),
    );
    let only = (!s.follows_graph()).then(|| {
        let mut only = toml_edit::Array::new();
        for r in s.rows.iter().filter(|r| r.on) {
            only.push(r.name.as_str());
        }
        toml_edit::Value::Array(only)
    });
    put(t, "only", only);
    for k in ["format", "bits", "params"] {
        t.remove(k);
    }
    // Per output: the keys that differ from the defaults.
    let stem = stem_of(graph);
    let wanted: Vec<(&Row, Keys)> = s
        .rows
        .iter()
        .filter(|r| r.on)
        .map(|r| {
            let file = r.file.trim();
            let named = file != output_file_name(&stem, &r.name, r.format);
            // A written file name's extension picks the format when none is
            // given.
            let implied = Path::new(file)
                .extension()
                .filter(|_| named)
                .and_then(|e| Format::from_name(&e.to_string_lossy()))
                .unwrap_or(format);
            let bits = d.bits.unwrap_or_else(|| default_bits(r.format, r.ty));
            // A size the graph does not give (#215); back to the bake
            // size over the graph's is written as that size.
            let own = (r.size != r.graph_size).then(|| {
                let at = r.size.unwrap_or(s.size);
                if at.0 == at.1 {
                    toml_edit::Value::from(i64::from(at.0))
                } else {
                    toml_edit::Value::from(size_text(at))
                }
            });
            let keys = [
                (
                    "format",
                    (r.format != implied).then(|| r.format.ext().into()),
                ),
                ("bits", (r.bits != bits).then(|| i64::from(r.bits).into())),
                ("file", named.then(|| file.into())),
                ("size", own),
            ];
            (r, keys)
        })
        .collect();
    if !t.contains_key("outputs") {
        if wanted
            .iter()
            .all(|(_, k)| k.iter().all(|(_, v)| v.is_none()))
        {
            return finish(doc, dir);
        }
        // A new outputs table: `[target.outputs.NAME]` headers, as the docs
        // write them.
        let mut outputs = Table::new();
        outputs.set_implicit(true);
        t.insert("outputs", Item::Table(outputs));
    }
    let outputs = t["outputs"]
        .as_table_like_mut()
        .ok_or("`outputs` of the target is not a table")?;
    // New entries follow the style of the existing ones: dotted keys, inline
    // tables or `[target.outputs.NAME]` headers.
    let dotted = outputs.is_dotted();
    let inline = outputs.iter().any(|(_, v)| v.is_inline_table());
    for (r, keys) in wanted {
        if !outputs.contains_key(&r.name) {
            if keys.iter().all(|(_, v)| v.is_none()) {
                continue;
            }
            let item = if inline {
                Item::Value(toml_edit::Value::InlineTable(Default::default()))
            } else {
                let mut o = Table::new();
                o.set_dotted(dotted);
                Item::Table(o)
            };
            outputs.insert(&r.name, item);
        }
        let o = outputs
            .get_mut(&r.name)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("`outputs.{}` of the target is not a table", r.name))?;
        for (k, v) in keys {
            put(o, k, v);
        }
        if o.is_empty() {
            outputs.remove(&r.name);
        }
    }
    if outputs.is_empty() {
        t.remove("outputs");
    }
    finish(doc, dir)
}

/// An output's keys in a target, each with its value or `None` to leave it
/// out.
type Keys = [(&'static str, Option<toml_edit::Value>); 4];

/// The manifest text of `doc`, once it reads back.
fn finish(doc: toml_edit::DocumentMut, dir: &Path) -> Result<String, String> {
    let out = doc.to_string();
    Manifest::parse(&out, dir).map_err(|e| format!("the result does not read back: {e}"))?;
    Ok(out)
}

/// The graph's file stem, which default file names start with.
pub fn stem_of(graph: &Path) -> String {
    graph
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "graph".into())
}

/// One export, ready to run on a worker thread.
#[derive(Clone, Debug)]
pub struct Job {
    pub graph: PathBuf,
    pub settings: Settings,
    pub out_dir: PathBuf,
    /// The manifest `isoline build` would use, for its defaults.
    pub manifest: Option<PathBuf>,
    /// Write the settings as a target into this manifest after a good export.
    pub remember: Option<PathBuf>,
}

impl Job {
    pub fn new(graph: &Path, settings: Settings) -> Job {
        let graph = absolute(graph);
        Job {
            out_dir: settings.out_dir(&graph),
            manifest: find_manifest(&graph),
            remember: settings.remember.then(|| remember_path(&graph)),
            settings,
            graph,
        }
    }
}

/// What an export did.
#[derive(Debug)]
pub struct Outcome {
    /// `isoline build`'s exit code.
    pub code: u8,
    /// Its output, as the terminal would show it.
    pub lines: Vec<String>,
    /// The files written and their sizes in bytes.
    pub files: Vec<(PathBuf, u64)>,
    pub out_dir: PathBuf,
    /// The sizes written, each once, in output order (#215).
    pub sizes: Vec<(u32, u32)>,
    pub elapsed: Duration,
    /// The manifest written, or why not.
    pub remembered: Option<Result<PathBuf, String>>,
}

/// F5 / `:bake` (#141): `isoline build GRAPH [--size N]` in-process, with
/// the graph's own manifest (the nearest `isoline.toml` from its folder up,
/// as Export finds it; none if there is none, whatever the editor's working
/// folder). A graph the manifest has a target for is baked as that target:
/// its file names, folder, size and params. Returns the exit code and the
/// lines `build` printed.
pub fn bake(graph: &Path, size: Option<(u32, u32)>) -> (u8, Vec<String>) {
    let term = isoline_cli::term::Term::capture();
    let args = BuildArgs {
        paths: vec![graph.to_path_buf()],
        size,
        manifest: find_manifest(graph),
        ..BuildArgs::default()
    };
    let manifest = match &args.manifest {
        Some(p) => Manifest::load(p)
            .map(Some)
            .map_err(|e| (isoline_cli::EXIT_USAGE, e.to_string())),
        None => Ok(None),
    };
    let code = match manifest.and_then(|m| build::resolve_targets(&args, m.as_ref())) {
        Ok(targets) => {
            build::build_targets(&term, &build::Baker::default(), &targets, &args.compile)
        }
        Err((code, msg)) => {
            term.verb("error", msg);
            code
        }
    };
    (code, term.take_lines())
}

/// Run an export: `isoline build` on the graph with the dialog's settings,
/// then, if asked and the bake succeeded, write the manifest target.
pub fn run(job: &Job) -> Outcome {
    use isoline_cli::term::Term;
    let t0 = Instant::now();
    let term = Term::capture();
    let s = &job.settings;
    let args = s.build_args(&job.graph, &job.out_dir, job.manifest.as_deref());
    // Not `build::find_manifest`, which searches from the current folder.
    let manifest = match &job.manifest {
        Some(p) => Manifest::load(p)
            .map(Some)
            .map_err(|e| (isoline_cli::EXIT_USAGE, e.to_string())),
        None => Ok(None),
    };
    let code = match manifest.and_then(|m| build::resolve_targets(&args, m.as_ref())) {
        Ok(mut targets) => {
            // The dialog's settings make every manifest target of the graph
            // the same export: bake it once.
            targets.truncate(1);
            for t in &mut targets {
                s.apply(t);
            }
            build::build_targets(&term, &build::Baker::default(), &targets, &args.compile)
        }
        Err((code, msg)) => {
            term.verb("error", msg);
            code
        }
    };
    let files = if code == 0 {
        s.files(&job.out_dir)
            .into_iter()
            .map(|p| {
                let n = std::fs::metadata(&p).map_or(0, |m| m.len());
                (p, n)
            })
            .collect()
    } else {
        Vec::new()
    };
    let remembered = (code == 0)
        .then_some(job.remember.as_ref())
        .flatten()
        .map(|path| {
            let text = match std::fs::read_to_string(path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            let dir = graph_dir(path);
            let out = remember(&text, &dir, &job.graph, s, &job.out_dir)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            std::fs::write(path, out).map_err(|e| format!("{}: {e}", path.display()))?;
            Ok(path.clone())
        });
    Outcome {
        code,
        lines: term.take_lines(),
        files,
        out_dir: job.out_dir.clone(),
        sizes: {
            let mut v: Vec<(u32, u32)> = Vec::new();
            for (_, at) in s.export_sizes() {
                if !v.contains(&at) {
                    v.push(at);
                }
            }
            v
        },
        elapsed: t0.elapsed(),
        remembered,
    }
}

/// `2.4 MB`, `310 KB`, `512 B`.
pub fn fmt_bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 20 => format!("{:.1} MB", n as f64 / f64::from(1 << 20)),
        n if n >= 1 << 10 => format!("{:.0} KB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

impl Outcome {
    /// The status line: what was written, how big, how long, and where.
    pub fn summary(&self) -> String {
        if self.code != 0 {
            return format!("export failed (exit {}); see diagnostics", self.code);
        }
        let bytes: u64 = self.files.iter().map(|f| f.1).sum();
        let mut s = format!(
            "exported {} file(s) · {} · {} · {:.2} s → {}/",
            self.files.len(),
            self.sizes
                .iter()
                .map(|(w, h)| format!("{w}×{h}"))
                .collect::<Vec<_>>()
                .join(" + "),
            fmt_bytes(bytes),
            self.elapsed.as_secs_f64(),
            // The folder's name: the status line is short; the
            // diagnostics pane has the full paths.
            self.out_dir.file_name().map_or_else(
                || self.out_dir.display().to_string(),
                |n| { n.to_string_lossy().into_owned() }
            )
        );
        match &self.remembered {
            Some(Ok(_)) => s.push_str(" · settings remembered"),
            Some(Err(_)) => s.push_str(" · could not remember settings (see diagnostics)"),
            None => {}
        }
        s
    }

    /// The diagnostics pane: each file with its size, the manifest, then
    /// the build's own output.
    pub fn log(&self) -> Vec<String> {
        let mut log: Vec<String> = self
            .files
            .iter()
            .map(|(p, n)| format!("  exported  {}  ({})", p.display(), fmt_bytes(*n)))
            .collect();
        if self.code == 0 {
            log.insert(0, format!("    folder  {}", self.out_dir.display()));
        }
        match &self.remembered {
            Some(Ok(p)) => log.push(format!("remembered  {}", p.display())),
            Some(Err(e)) => log.push(format!("     error  {e}")),
            None => {}
        }
        log.extend(self.lines.iter().cloned());
        log
    }
}

/// Open a folder in the system's file manager.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(program)
        .arg(dir)
        .spawn()
        .map(|_| ())
}

/// The native folder picker, starting in `dir`. `None` if cancelled.
pub fn pick_folder(dir: &Path) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Export to folder")
        .set_directory(dir)
        .pick_folder()
}

/// What has the keyboard in the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Nothing,
    /// A text field (folder, size, a file name).
    Text,
    /// A button or checkbox, focused with Tab.
    Button,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Export,
    Cancel,
}

/// What a key does in the dialog (#58's rule): Esc cancels; Enter exports,
/// unless Tab put the keyboard on a button or checkbox, which Enter (and
/// Space) then presses.
pub fn key_action(key: Key, focus: Focus) -> Option<Action> {
    match key {
        Key::Escape => Some(Action::Cancel),
        Key::Enter if focus != Focus::Button => Some(Action::Export),
        _ => None,
    }
}

fn gcd(a: u32, b: u32) -> u32 {
    if b == 0 { a.max(1) } else { gcd(b, a % b) }
}

/// `w:h` in lowest terms (each at least 1).
pub fn reduce((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = (w.max(1), h.max(1));
    let g = gcd(w, h);
    (w / g, h / g)
}

/// The size with `long` pixels on the longer side at aspect `a:b`, the
/// shorter side rounded (each side 1..=16384).
pub fn at_aspect(long: u32, (a, b): (u32, u32)) -> (u32, u32) {
    let long = long.clamp(1, MAX_SIDE);
    let (a, b) = (u64::from(a.max(1)), u64::from(b.max(1)));
    let side =
        |x: u64, y: u64| ((u64::from(long) * x + y / 2) / y).clamp(1, MAX_SIDE.into()) as u32;
    if a >= b {
        (long, side(b, a))
    } else {
        (side(a, b), long)
    }
}

/// `2:1` for a size in small terms, else the ratio to one (`1.78:1`).
pub fn aspect_label(size: (u32, u32)) -> String {
    let (a, b) = reduce(size);
    if a <= 32 && b <= 32 {
        format!("{a}:{b}")
    } else {
        format!("{:.2}:1", f64::from(size.0) / f64::from(size.1.max(1)))
    }
}

/// What a size comes to: `2048 × 1024 · 2:1 · 2.1 MP` (#148).
pub fn size_summary(size: (u32, u32)) -> String {
    let px = u64::from(size.0) * u64::from(size.1);
    let count = if px >= 100_000 {
        format!("{:.1} MP", px as f64 / 1e6)
    } else {
        format!("{px} px")
    };
    format!("{} × {} · {} · {count}", size.0, size.1, aspect_label(size))
}

/// The dialog's width and height fields, with an aspect lock (#148).
/// Typing `WxH` in either field sets both.
#[derive(Clone, Debug, PartialEq)]
pub struct SizeFields {
    pub width: String,
    pub height: String,
    /// While on, typing one side sets the other at [`Self::aspect`].
    pub lock: bool,
    /// The locked aspect, W:H in lowest terms.
    pub aspect: (u32, u32),
}

impl SizeFields {
    pub fn new(size: (u32, u32)) -> SizeFields {
        SizeFields {
            width: size.0.to_string(),
            height: size.1.to_string(),
            lock: true,
            aspect: reduce(size),
        }
    }

    fn put(&mut self, (w, h): (u32, u32)) {
        self.width = w.to_string();
        self.height = h.to_string();
    }

    /// The size the fields hold; `Err` names the field at fault.
    pub fn get(&self) -> Result<(u32, u32), String> {
        let side = |name: &str, t: &str| match isoline_io::manifest::parse_size(t.trim()) {
            Ok((w, h)) if w == h => Ok(w),
            Ok(_) => Err(format!("{name}: one number")),
            Err(_) => Err(format!("{name}: 1 to {MAX_SIDE} pixels")),
        };
        Ok((side("width", &self.width)?, side("height", &self.height)?))
    }

    /// `WxH` typed into one field: both sides, and the lock's aspect.
    fn pair(&mut self, text: &str) -> bool {
        match isoline_io::manifest::parse_size(text.trim()) {
            Ok((w, h)) if text.contains(['x', 'X', '×']) => {
                self.put((w, h));
                self.aspect = reduce((w, h));
                true
            }
            _ => false,
        }
    }

    /// The width field was typed into: with the lock on, the height follows.
    pub fn width_edited(&mut self) {
        let text = self.width.clone();
        if self.pair(&text) || !self.lock {
            return;
        }
        if let Ok(w) = text.trim().parse::<u32>()
            && (1..=MAX_SIDE).contains(&w)
        {
            let (a, b) = self.aspect;
            let h = (u64::from(w) * u64::from(b) + u64::from(a) / 2) / u64::from(a);
            self.height = h.clamp(1, MAX_SIDE.into()).to_string();
        }
    }

    /// The height field was typed into: with the lock on, the width follows.
    pub fn height_edited(&mut self) {
        let text = self.height.clone();
        if self.pair(&text) || !self.lock {
            return;
        }
        if let Ok(h) = text.trim().parse::<u32>()
            && (1..=MAX_SIDE).contains(&h)
        {
            let (a, b) = self.aspect;
            let w = (u64::from(h) * u64::from(a) + u64::from(b) / 2) / u64::from(b);
            self.width = w.clamp(1, MAX_SIDE.into()).to_string();
        }
    }

    /// The aspect a size preset keeps: the lock's, else the fields'.
    fn current_aspect(&self) -> (u32, u32) {
        match (self.lock, self.get()) {
            (false, Ok(s)) => reduce(s),
            _ => self.aspect,
        }
    }

    /// A size preset: `n` on the longer side at the current aspect.
    pub fn set_long(&mut self, n: u32) {
        let a = self.current_aspect();
        self.put(at_aspect(n, a));
    }

    /// An aspect preset: keeps the longer side, and locks the aspect.
    pub fn set_aspect(&mut self, a: (u32, u32)) {
        let long = self.get().map_or(1024, |(w, h)| w.max(h));
        self.aspect = reduce(a);
        self.lock = true;
        self.put(at_aspect(long, self.aspect));
    }

    /// Turning the lock on locks the fields' aspect.
    pub fn set_lock(&mut self, on: bool) {
        self.lock = on;
        if on && let Ok(s) = self.get() {
            self.aspect = reduce(s);
        }
    }

    /// The size preset showing as chosen: the longer side.
    pub fn long(&self) -> Option<u32> {
        self.get().ok().map(|(w, h)| w.max(h))
    }

    /// The aspect preset showing as chosen.
    pub fn shown_aspect(&self) -> Option<(u32, u32)> {
        self.get().ok().map(reduce)
    }
}

/// The dialog while it is open.
pub struct Dialog {
    pub settings: Settings,
    /// The width and height fields.
    pub size: SizeFields,
    /// Each row's own size as typed (`2048`, `2048x1024`); empty is the
    /// dialog's size (#215).
    pub row_sizes: Vec<String>,
    /// The multiplier as typed (`2`, `0.5`, `1/4`).
    pub scale: String,
    /// The graph's file stem (`untitled` before it is saved).
    pub stem: String,
    /// The folder an empty folder field means.
    pub graph_dir: Option<PathBuf>,
    /// Where "remember settings" writes, and whether that target exists.
    pub remember_at: Option<(PathBuf, bool)>,
    /// Params the existing target overrides (exported with the graph's
    /// values instead; remembering drops the overrides).
    pub overrides: Vec<String>,
    pub error: Option<String>,
    /// The text fields drawn last frame, so Enter in one exports.
    pub text_ids: Vec<egui::Id>,
    /// The key and text input of this frame, held back from the panes
    /// and handed to the dialog.
    pub input: Vec<egui::Event>,
    /// Enter or Esc pressed this frame.
    pub action: Option<Action>,
}

impl Dialog {
    pub fn new(settings: Settings, stem: String, graph: Option<&Path>) -> Dialog {
        let (remember_at, overrides) = match graph {
            Some(g) => {
                let path = remember_path(g);
                let target = path
                    .is_file()
                    .then(|| Manifest::load(&path).ok())
                    .flatten()
                    .and_then(|m| existing_target(&m, g));
                let overrides = target
                    .as_ref()
                    .map(|t| t.params.iter().map(|(k, _)| k.clone()).collect())
                    .unwrap_or_default();
                (Some((path, target.is_some())), overrides)
            }
            None => (None, Vec::new()),
        };
        Dialog {
            size: SizeFields::new(settings.size),
            row_sizes: settings
                .rows
                .iter()
                .map(|r| r.size.map(size_text).unwrap_or_default())
                .collect(),
            scale: scale_text(settings.scale),
            settings,
            stem,
            graph_dir: graph.map(|g| absolute(&graph_dir(g))),
            remember_at,
            overrides,
            error: None,
            text_ids: Vec::new(),
            input: Vec::new(),
            action: None,
        }
    }

    /// Read the size fields, each row's size and the multiplier; `Err`
    /// names the first problem. What reads is set even so.
    pub fn parse_size(&mut self) -> Result<(), String> {
        let mut first = Ok(());
        match self.size.get() {
            Ok(s) => self.settings.size = s,
            Err(e) => first = Err(e),
        }
        for (r, t) in self.settings.rows.iter_mut().zip(&self.row_sizes) {
            match t.trim() {
                "" => r.size = None,
                t => match isoline_io::manifest::parse_size(t) {
                    Ok(s) => r.size = Some(s),
                    Err(e) => {
                        if first.is_ok() {
                            first = Err(format!("`{}`: {e}", r.name));
                        }
                    }
                },
            }
        }
        match build::parse_scale(&self.scale) {
            Ok(v) => self.settings.scale = v,
            Err(e) => {
                if first.is_ok() {
                    first = Err(e);
                }
            }
        }
        first
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outs() -> Vec<(String, Type)> {
        vec![
            ("height".into(), Type::Float),
            ("normal".into(), Type::Vec3),
            ("albedo".into(), Type::Color),
        ]
    }

    #[test]
    fn defaults_follow_the_cli() {
        let s = Settings::fresh("cells", &outs(), &[], (512, 512), Backend::Auto);
        assert_eq!(s.size, (512, 512));
        assert_eq!(s.folder, "");
        let files: Vec<&str> = s.rows.iter().map(|r| r.file.as_str()).collect();
        assert_eq!(
            files,
            ["cells_height.png", "cells_normal.png", "cells_albedo.png"]
        );
        for r in &s.rows {
            assert!(r.on);
            assert_eq!(r.bits, default_bits(Format::Png, r.ty));
        }
        assert_eq!(s.rows[0].bits, 16);
        assert_eq!(s.rows[2].bits, 8);
    }

    #[test]
    fn format_changes_carry_bits_and_names() {
        let mut s = Settings::fresh("cells", &outs(), &[], (512, 512), Backend::Auto);
        let r = &mut s.rows[0];
        r.set_format("cells", Format::Exr);
        assert_eq!((r.file.as_str(), r.bits), ("cells_height.exr", 32));
        let r = &mut s.rows[1];
        r.file = "n.png".into();
        r.set_format("cells", Format::Exr);
        assert_eq!(r.file, "n.exr");
        let r = &mut s.rows[2];
        r.file = "custom".into();
        r.set_format("cells", Format::Exr);
        assert_eq!(r.file, "custom");
        s.restem("cells", "rock");
        assert_eq!(s.rows[0].file, "rock_height.exr");
        assert_eq!(s.rows[1].file, "n.exr");
    }

    #[test]
    fn dialog_maps_onto_build_options() {
        let mut s = Settings::fresh("cells", &outs(), &[], (512, 512), Backend::Cpu);
        s.size = (2048, 1024);
        s.rows[1].on = false;
        s.rows[0].set_format("cells", Format::Exr);
        s.rows[0].bits = 16;
        s.rows[2].file = "BaseColor.png".into();
        let graph = Path::new("proj/cells.isoline");
        let out = s.out_dir(graph);
        assert_eq!(out, Path::new("proj"));
        let args = s.build_args(graph, &out, None);
        assert_eq!(args.paths, [graph]);
        assert_eq!(args.size, Some((2048, 1024)));
        assert_eq!(args.out.as_deref(), Some(Path::new("proj")));
        assert_eq!(args.backend, Some(Backend::Cpu));
        assert!(args.force);
        // What `resolve_targets` makes of those flags (the graph need not
        // exist here).
        let mut t = Target {
            graph: graph.into(),
            size: (2048, 1024),
            scale: 1.0,
            out_dir: out.clone(),
            backend: Backend::Cpu,
            format: Format::Png,
            bits: None,
            seed: None,
            params: Vec::new(),
            only: Vec::new(),
            outputs: Default::default(),
            force: true,
            tile: None,
        };
        let t = &mut t;
        s.apply(t);
        assert_eq!(t.only, ["height", "albedo"]);
        assert_eq!(build::encoding_for(t, "height"), (Format::Exr, Some(16)));
        assert_eq!(build::encoding_for(t, "albedo"), (Format::Png, Some(8)));
        assert_eq!(t.outputs["albedo"].file.as_deref(), Some("BaseColor.png"));
        assert!(!t.outputs.contains_key("normal"));
        // All on: no `only`.
        s.rows[1].on = true;
        s.apply(t);
        assert!(t.only.is_empty());
        // A relative folder is relative to the graph's.
        s.folder = "out".into();
        assert_eq!(s.out_dir(graph), Path::new("proj").join("out"));
    }

    #[test]
    fn check_catches_empty_and_clashing_names() {
        let mut s = Settings::fresh("cells", &outs(), &[], (512, 512), Backend::Cpu);
        assert!(s.check().is_ok());
        s.rows[1].file = "CELLS_height.png".into();
        assert!(s.check().unwrap_err().contains("both written"));
        s.rows[1].on = false;
        assert!(s.check().is_ok());
        s.rows[0].file = " ".into();
        assert!(s.check().unwrap_err().contains("no file name"));
        for r in &mut s.rows {
            r.on = false;
        }
        assert_eq!(s.check().unwrap_err(), "no outputs selected");
    }

    #[test]
    fn sync_keeps_rows_and_adds_new_outputs() {
        let mut s = Settings::fresh("cells", &outs(), &[], (512, 512), Backend::Cpu);
        s.rows[0].on = false;
        s.sync(
            "cells",
            &[
                ("rough".into(), Type::Float),
                ("height".into(), Type::Float),
            ],
            &[],
        );
        let names: Vec<_> = s.rows.iter().map(|r| (r.name.as_str(), r.on)).collect();
        assert_eq!(names, [("rough", true), ("height", false)]);
    }

    #[test]
    fn keys() {
        use Action::*;
        assert_eq!(key_action(Key::Escape, Focus::Text), Some(Cancel));
        assert_eq!(key_action(Key::Escape, Focus::Button), Some(Cancel));
        assert_eq!(key_action(Key::Enter, Focus::Nothing), Some(Export));
        assert_eq!(key_action(Key::Enter, Focus::Text), Some(Export));
        // Tab to Cancel, then Enter: the button's.
        assert_eq!(key_action(Key::Enter, Focus::Button), None);
        assert_eq!(key_action(Key::Space, Focus::Nothing), None);
    }

    #[test]
    fn paths() {
        let dir = absolute(Path::new("proj"));
        assert_eq!(relative(&dir.join("a/b.isoline"), &dir), "a/b.isoline");
        assert_eq!(relative(&dir, &dir), ".");
        assert_eq!(relative(&dir.join("x/../y"), &dir), "y");
        let other = absolute(Path::new("elsewhere"));
        assert!(Path::new(&relative(&other, &dir)).is_absolute());
        assert!(same_path(&dir.join("a/./b"), &dir.join("a/c/../b")));
        assert_eq!(size_text((512, 512)), "512");
        assert_eq!(size_text((512, 256)), "512x256");
        assert_eq!(fmt_bytes(512), "512 B");
        assert_eq!(fmt_bytes(3 << 20), "3.0 MB");
    }

    fn remembered(text: &str, s: &Settings) -> (String, Manifest) {
        let dir = absolute(Path::new("proj"));
        let graph = dir.join("mat/cells.isoline");
        let out = remember(text, &dir, &graph, s, &dir.join("tex")).unwrap();
        let m = Manifest::parse(&out, &dir).unwrap();
        (out, m)
    }

    /// The graph's `#[export]` and `#[size]` (#152, #215).
    fn graph_settings() -> Vec<OutSettings> {
        let o = |name: &str, export, size| OutSettings {
            name: name.into(),
            export,
            size,
        };
        vec![
            o("height", true, Some((2048, 1024))),
            o("normal", false, None),
            o("albedo", true, None),
        ]
    }

    /// #152, #215: the rows start from the graph; only what differs from
    /// it becomes `--only`; every row's size and the multiplier reach the
    /// build.
    #[test]
    fn rows_start_from_the_graph() {
        let graph = graph_settings();
        let mut s = Settings::fresh("cells", &outs(), &graph, (512, 512), Backend::Cpu);
        let rows: Vec<_> = s
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.on, r.size))
            .collect();
        assert_eq!(
            rows,
            [
                ("height", true, Some((2048, 1024))),
                ("normal", false, None),
                ("albedo", true, None),
            ]
        );
        assert!(s.follows_graph());
        s.scale = 0.5;
        assert_eq!(
            s.export_sizes(),
            [("height", (1024, 512)), ("albedo", (256, 256))]
        );
        let mut t = Target {
            graph: "cells.isoline".into(),
            size: s.size,
            scale: 1.0,
            out_dir: "out".into(),
            backend: Backend::Cpu,
            format: Format::Png,
            bits: None,
            seed: None,
            params: Vec::new(),
            only: vec!["normal".into()],
            outputs: Default::default(),
            force: true,
            tile: None,
        };
        s.apply(&mut t);
        assert!(t.only.is_empty(), "the graph's own choice: no --only");
        assert_eq!(t.scale, 0.5);
        assert_eq!(t.outputs["height"].size, Some((2048, 1024)));
        assert_eq!(t.outputs["albedo"].size, Some((512, 512)));
        assert!(!t.outputs.contains_key("normal"));
        // Checking a preview-only output names every checked one.
        s.rows[1].on = true;
        s.apply(&mut t);
        assert_eq!(t.only, ["height", "normal", "albedo"]);
        // The graph changes: a row that was the graph's follows it, one
        // changed here stays.
        let mut graph = graph;
        graph[0].export = false;
        graph[0].size = Some((64, 64));
        graph[1].export = true;
        s.rows[2].size = Some((32, 32));
        graph[2].size = Some((128, 128));
        s.sync("cells", &outs(), &graph);
        let rows: Vec<_> = s
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.on, r.size))
            .collect();
        assert_eq!(
            rows,
            [
                ("height", false, Some((64, 64))),
                ("normal", true, None),
                ("albedo", true, Some((32, 32))),
            ]
        );
    }

    /// #152, #215: a manifest target's `only` and per-output `size` win over
    /// the graph; remembering writes only what differs from the graph.
    #[test]
    fn the_manifest_overrides_the_graph() {
        let graph = graph_settings();
        let text = "[[target]]\ngraph = \"mat/cells.isoline\"\nonly = [\"normal\"]\n\n[target.outputs.normal]\nsize = \"64x32\"\n";
        let g = absolute(Path::new("proj/mat/cells.isoline"));
        let m = Manifest::parse(text, &absolute(Path::new("proj"))).unwrap();
        let t = existing_target(&m, &g).unwrap();
        let s = Settings::from_target("cells", &outs(), &graph, &t);
        let rows: Vec<_> = s
            .rows
            .iter()
            .map(|r| (r.name.as_str(), r.on, r.size))
            .collect();
        assert_eq!(
            rows,
            [
                ("height", false, Some((2048, 1024))),
                ("normal", true, Some((64, 32))),
                ("albedo", false, None),
            ]
        );
        // Remembering: `only` and the size stay, as they differ from the
        // graph.
        let (out, back) = remembered(text, &s);
        let t = &back.targets[0];
        assert_eq!(t.only, ["normal"], "{out}");
        assert_eq!(
            t.outputs["normal"].size.map(|z| z.get()),
            Some((64, 32)),
            "{out}"
        );
        // As the graph says: neither is written.
        let mut s = s;
        for r in &mut s.rows {
            (r.on, r.size) = (r.graph_on, r.graph_size);
        }
        let (out, back) = remembered(text, &s);
        let t = &back.targets[0];
        assert!(t.only.is_empty(), "{out}");
        // (An output that is not exported keeps its entry, as before.)
        assert!(
            ["height", "albedo"]
                .iter()
                .all(|n| t.outputs.get(*n).is_none_or(|o| o.size.is_none())),
            "{out}"
        );
        // A row back at the bake size over the graph's `#[size]` writes the
        // bake size.
        s.rows[0].size = None;
        let (out, back) = remembered(text, &s);
        assert_eq!(
            back.targets[0].outputs["height"].size.map(|z| z.get()),
            Some((1024, 1024)),
            "{out}"
        );
    }

    /// #215: the dialog's size fields, per row, and its multiplier.
    #[test]
    fn dialog_reads_row_sizes_and_the_multiplier() {
        let s = Settings::fresh(
            "cells",
            &outs(),
            &graph_settings(),
            (512, 512),
            Backend::Cpu,
        );
        let mut d = Dialog::new(s, "cells".into(), None);
        assert_eq!(d.row_sizes, ["2048x1024", "", ""]);
        assert_eq!(d.scale, "1");
        d.row_sizes[2] = "300x200".into();
        d.scale = "1/4".into();
        assert_eq!(d.parse_size(), Ok(()));
        assert_eq!(d.settings.rows[2].size, Some((300, 200)));
        assert_eq!(d.settings.scale, 0.25);
        assert_eq!(
            d.settings.export_sizes(),
            [("height", (512, 256)), ("albedo", (75, 50))]
        );
        d.row_sizes[0].clear();
        d.scale = "2".into();
        d.parse_size().unwrap();
        assert_eq!(d.settings.rows[0].size, None);
        assert_eq!(d.settings.export_sizes()[0], ("height", (1024, 1024)));
        d.row_sizes[2] = "huge".into();
        assert!(d.parse_size().unwrap_err().contains("`albedo`"));
        d.row_sizes[2].clear();
        d.scale = "0".into();
        assert!(d.parse_size().unwrap_err().contains("invalid scale"));
        assert_eq!(scale_text(0.25), "0.25");
        assert_eq!(scale_text(4.0), "4");
    }

    #[test]
    fn remember_creates_a_target() {
        let mut s = Settings::fresh("cells", &outs(), &[], (1024, 1024), Backend::Cpu);
        s.rows[0].set_format("cells", Format::Exr);
        s.rows[0].bits = 16;
        s.rows[1].on = false;
        s.rows[2].file = "cells_BaseColor.png".into();
        let (text, m) = remembered("", &s);
        assert_eq!(m.targets.len(), 1, "{text}");
        let t = &m.targets[0];
        assert_eq!(t.graph, "mat/cells.isoline");
        assert_eq!(t.size, None, "the default size is left out: {text}");
        assert_eq!(t.backend.as_deref(), Some("cpu"));
        assert_eq!(t.out_dir.as_deref(), Some("tex"));
        assert_eq!(t.only, ["height", "albedo"]);
        assert_eq!(t.outputs["height"].format.as_deref(), Some("exr"));
        assert_eq!(t.outputs["height"].bits, Some(16));
        assert_eq!(t.outputs["height"].file, None);
        assert_eq!(t.outputs["albedo"].bits, None, "default bits are left out");
        assert_eq!(t.outputs["albedo"].format, None, "so is the default format");
        assert!(!t.outputs.contains_key("normal"));
        // `[target.outputs.NAME]` tables, as the docs write them.
        assert!(
            text.contains(
                "[target.outputs.height]
"
            ),
            "{text}"
        );
        assert!(!text.contains("outputs.height.format"), "{text}");
        assert_eq!(
            t.outputs["albedo"].file.as_deref(),
            Some("cells_BaseColor.png")
        );
        // Reading it back gives the same settings.
        let back = existing_target(&m, &absolute(Path::new("proj/mat/cells.isoline"))).unwrap();
        let mut again = Settings::from_target("cells", &outs(), &[], &back);
        again.folder = s.folder.clone();
        assert_eq!(again.rows, s.rows);
        assert_eq!(again.size, s.size);
        assert_eq!(again.backend, s.backend);
        assert_eq!(back.out_dir, absolute(Path::new("proj")).join("tex"));
    }

    #[test]
    fn remember_updates_only_the_graphs_target() {
        let text = "\
# my project
[project]
out_dir = \"gen\"

[[target]]
graph = \"mat/cells.isoline\"   # the cells
size  = 256
format = \"exr\"
params = { scale = 3 }

  [target.outputs.height]
  file = \"h.exr\"

[[target]]
graph = \"other.isoline\"
size  = 64

  [target.outputs.albedo]
  file = \"o.png\"
";
        let mut s = Settings::fresh("cells", &outs(), &[], (2048, 2048), Backend::Gpu);
        s.size = (2048, 512);
        let (out, m) = remembered(text, &s);
        assert!(out.starts_with("# my project\n[project]"), "{out}");
        assert!(out.contains("# the cells"), "{out}");
        assert_eq!(m.targets.len(), 2, "{out}");
        let t = &m.targets[0];
        assert_eq!(t.size.unwrap().get(), (2048, 512));
        assert_eq!(t.format, None);
        assert!(t.params.is_empty());
        assert!(t.only.is_empty());
        // Every output is at its default now, so `outputs` goes.
        assert!(t.outputs.is_empty(), "{out}");
        assert!(!out.contains("h.exr"), "{out}");
        let o = &m.targets[1];
        assert_eq!(o.graph, "other.isoline");
        assert_eq!(o.size.unwrap().get(), (64, 64));
        assert_eq!(o.outputs.len(), 1);
        assert_eq!(o.outputs["albedo"].file.as_deref(), Some("o.png"));
        // Remembering again changes nothing.
        let (twice, _) = remembered(&out, &s);
        assert_eq!(twice, out);
    }

    #[test]
    fn remember_keeps_the_layout_and_writes_only_what_differs() {
        // #142: tables stay tables, and `[defaults]` are not copied in.
        let text = "[defaults]
size = 512
backend = \"gpu\"

[project]
out_dir = \"gen\"

[[target]]
graph = \"mat/cells.isoline\"

  [target.outputs.albedo]
  file = \"cells_BaseColor.png\" # the engine's name

[[target]]
graph = \"other.isoline\"
";
        let dir = absolute(Path::new("proj"));
        let graph = dir.join("mat/cells.isoline");
        let m = Manifest::parse(text, &dir).unwrap();
        let t = existing_target(&m, &graph).unwrap();
        let s = Settings::from_target("cells", &outs(), &[], &t);
        // Unchanged settings write the same text back.
        let same = remember(text, &dir, &graph, &s, &t.out_dir).unwrap();
        assert_eq!(same, text);
        // A change touches only its own lines.
        let mut s2 = s.clone();
        s2.rows[0].set_format("cells", Format::Exr);
        let out = remember(text, &dir, &graph, &s2, &t.out_dir).unwrap();
        for k in ["size =", "backend =", "out_dir ="] {
            assert_eq!(
                out.matches(k).count(),
                text.matches(k).count(),
                "{k}: {out}"
            );
        }
        assert!(
            out.contains(
                "  [target.outputs.albedo]
  file = \"cells_BaseColor.png\" # the engine's name
"
            ),
            "{out}"
        );
        assert!(
            !out.contains("outputs.height.") && !out.contains("outputs.albedo."),
            "{out}"
        );
        let m2 = Manifest::parse(&out, &dir).unwrap();
        assert_eq!(
            m2.targets[0].outputs["height"].format.as_deref(),
            Some("exr")
        );
        assert!(
            m2.targets[1].outputs.is_empty(),
            "stays in its own target: {out}"
        );
        // It reads back as the settings it was given.
        let back = existing_target(&m2, &graph).unwrap();
        let again = Settings::from_target("cells", &outs(), &[], &back);
        assert_eq!(again.rows, s2.rows);
        assert_eq!(again.size, (512, 512));
        assert_eq!(again.backend, Backend::Gpu);
        // And setting it back removes the entry again.
        assert_eq!(remember(&out, &dir, &graph, &s, &t.out_dir).unwrap(), text);
        // Dotted keys stay dotted.
        let dotted = "[[target]]
graph = \"mat/cells.isoline\"
outputs.albedo.file = \"a.png\"
";
        let out = remember(dotted, &dir, &graph, &s2, &dir.join("out")).unwrap();
        assert!(
            out.contains("outputs.albedo.file = \"cells_BaseColor.png\""),
            "{out}"
        );
        assert!(out.contains("outputs.height.format = \"exr\""), "{out}");
        assert!(!out.contains("[target.outputs"), "{out}");
    }

    #[test]
    fn remember_rejects_a_broken_manifest() {
        let s = Settings::fresh("cells", &outs(), &[], (64, 64), Backend::Cpu);
        let dir = absolute(Path::new("proj"));
        let g = dir.join("cells.isoline");
        assert!(remember("[[target]\n", &dir, &g, &s, &dir).is_err());
        assert!(remember("target = 3\n", &dir, &g, &s, &dir).is_err());
    }

    // ---- exports against `isoline build` --------------------------------

    /// `isoline build ARGS...`, parsed by the CLI's own flags and run by its
    /// entry point.
    fn isoline_build(args: &[&str]) -> u8 {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            build: BuildArgs,
        }
        let cli = Cli::try_parse_from(std::iter::once("isoline-build").chain(args.iter().copied()))
            .expect("flags parse");
        build::run(&cli.build)
    }

    /// A fresh folder under the system temp folder.
    fn temp(name: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d =
            std::env::temp_dir().join(format!("isoline-export-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn repo() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
        }
    }

    fn outputs_of(graph: &Path) -> Vec<(String, Type)> {
        let src = std::fs::read_to_string(graph).unwrap();
        let c = isoline_lang::compile(
            &src,
            &isoline_lang::Options {
                images: isoline_cli::images_for(Some(graph)),
                ..Default::default()
            },
        );
        assert_eq!(c.error_count(), 0, "{:?}", c.diagnostics);
        c.outputs.clone()
    }

    /// Export `graph` with `s` into `<root>/editor`, build it with the
    /// equivalent `isoline build` flags into `<root>/cli`, and compare.
    fn export_matches_cli(root: &Path, graph: &Path, mut s: Settings, flags: &[&str]) {
        let ed = root.join("editor");
        s.folder = ed.to_string_lossy().into_owned();
        let job = Job::new(graph, s.clone());
        assert_eq!(
            job.manifest, None,
            "no stray isoline.toml above the temp dir"
        );
        let o = run(&job);
        assert_eq!(o.code, 0, "{:#?}", o.lines);
        assert_eq!(o.files.len(), s.rows.iter().filter(|r| r.on).count());
        let cli = root.join("cli");
        let (g, c) = (graph.to_string_lossy(), cli.to_string_lossy());
        let mut args = vec![g.as_ref(), "--out", c.as_ref()];
        args.extend_from_slice(flags);
        assert_eq!(isoline_build(&args), 0);
        let mut names: Vec<_> = std::fs::read_dir(&cli)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name())
            .collect();
        names.sort();
        assert_eq!(names.len(), o.files.len(), "{names:?}");
        for (p, n) in &o.files {
            let name = p.file_name().unwrap();
            let a = std::fs::read(p).unwrap();
            let b = std::fs::read(cli.join(name)).unwrap();
            assert_eq!(a.len() as u64, *n);
            assert!(a == b, "{} differs from isoline build's", name.display());
        }
    }

    /// The starter graph, at a non-preset size, with a subset of outputs,
    /// EXR and non-default bit depths: the same bytes as `isoline build`.
    #[test]
    fn export_matches_isoline_build() {
        let root = temp("starter");
        let graph = root.join("starter.isoline");
        std::fs::write(&graph, crate::doc::STARTER).unwrap();
        let mut s = Settings::fresh("starter", &outputs_of(&graph), &[], (64, 64), Backend::Cpu);
        s.size = (96, 48);
        s.rows[0].set_format("starter", Format::Exr); // height: exr 32
        s.rows[1].on = false; // normal
        s.rows[2].bits = 16; // albedo: png 16
        // The same with the CLI: one call per encoding, as flags are per run.
        export_matches_cli(
            &root.join("a"),
            &graph,
            {
                let mut s = s.clone();
                s.rows[2].on = false;
                s
            },
            &[
                "--size",
                "96x48",
                "--backend",
                "cpu",
                "--only",
                "height",
                "--format",
                "exr",
            ],
        );
        export_matches_cli(
            &root.join("b"),
            &graph,
            {
                let mut s = s.clone();
                s.rows[0].on = false;
                s
            },
            &[
                "--size",
                "96x48",
                "--backend",
                "cpu",
                "--only",
                "albedo",
                "--bits",
                "16",
            ],
        );
        // Everything at the defaults.
        let s = Settings::fresh("starter", &outputs_of(&graph), &[], (64, 64), Backend::Cpu);
        export_matches_cli(
            &root.join("c"),
            &graph,
            s,
            &["--size", "64", "--backend", "cpu"],
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A graph with passes (#75/#76) and one reading images (#70), whose
    /// paths are relative to the graph, not to the current folder.
    #[test]
    fn passes_and_images_export_like_isoline_build() {
        let root = temp("passes");
        copy_dir(&repo().join("tests/passes"), &root.join("passes"));
        std::fs::copy(
            repo().join("examples/blur.isoline"),
            root.join("passes/blur.isoline"),
        )
        .unwrap();
        copy_dir(&repo().join("tests/images"), &root.join("images"));
        assert!(!root.join("passes/images").exists());
        for name in ["blur", "image"] {
            let graph = root.join(format!("passes/{name}.isoline"));
            let s = Settings::fresh(name, &outputs_of(&graph), &[], (64, 64), Backend::Cpu);
            export_matches_cli(
                &root.join(name),
                &graph,
                s,
                &["--size", "64", "--backend", "cpu"],
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// "Remember settings" writes a target that `isoline build`, run on the
    /// manifest alone, turns into the same files.
    #[test]
    fn remembered_target_rebuilds_the_export() {
        let root = temp("remember");
        let graph = root.join("mat/starter.isoline");
        std::fs::create_dir_all(graph.parent().unwrap()).unwrap();
        std::fs::write(&graph, crate::doc::STARTER).unwrap();
        // A manifest above the graph, with a seed default the export uses.
        let manifest = root.join(MANIFEST_NAME);
        std::fs::write(&manifest, "[defaults]\nseed = 7\n").unwrap();
        let mut s = Settings::fresh("starter", &outputs_of(&graph), &[], (64, 64), Backend::Cpu);
        s.folder = "../tex".into();
        s.size = (80, 40);
        s.remember = true;
        s.rows[0].set_format("starter", Format::Exr);
        s.rows[1].on = false;
        s.rows[2].file = "starter_BaseColor.png".into();
        let job = Job::new(&graph, s.clone());
        assert!(same_path(job.manifest.as_deref().unwrap(), &manifest));
        let o = run(&job);
        assert_eq!(o.code, 0, "{:#?}", o.lines);
        assert!(matches!(&o.remembered, Some(Ok(p)) if same_path(p, &manifest)));
        let first: Vec<Vec<u8>> = o
            .files
            .iter()
            .map(|f| std::fs::read(&f.0).unwrap())
            .collect();
        for f in &o.files {
            std::fs::remove_file(&f.0).unwrap();
        }
        let m = manifest.to_string_lossy();
        assert_eq!(isoline_build(&["--manifest", m.as_ref(), "--force"]), 0);
        for (f, bytes) in o.files.iter().zip(&first) {
            assert!(
                std::fs::read(&f.0).unwrap() == *bytes,
                "{} differs",
                f.0.display()
            );
        }
        // The manifest is kept as it was, and its seed reached the export
        // (the CLI used it above, so the bytes would differ otherwise).
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(text.starts_with("[defaults]\nseed = 7\n"), "{text}");
        // The dialog starts from the target next time.
        let mm = Manifest::load(&manifest).unwrap();
        let t = existing_target(&mm, &graph).unwrap();
        let back = Settings::from_target("starter", &outputs_of(&graph), &[], &t);
        assert_eq!(back.rows, s.rows);
        assert_eq!(back.size, (80, 40));
        assert!(same_path(&t.out_dir, &root.join("tex")));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// F5 bakes as `isoline build` does for the graph's manifest target
    /// (#141): the target's file names and folder, with the manifest found
    /// from the graph's folder, not the editor's working folder.
    #[test]
    fn f5_bakes_the_manifest_target() {
        let root = temp("f5");
        let graph = root.join("graphs/example.isoline");
        std::fs::create_dir_all(graph.parent().unwrap()).unwrap();
        std::fs::write(&graph, crate::doc::STARTER).unwrap();
        std::fs::write(
            root.join(MANIFEST_NAME),
            "[project]\nout_dir = \"tex\"\n[defaults]\nbackend = \"cpu\"\n\n[[target]]\ngraph = \"graphs/example.isoline\"\n  [target.outputs.albedo]\n  file = \"example_BaseColor.png\"\n",
        )
        .unwrap();
        let (code, lines) = bake(&graph, Some((16, 16)));
        assert_eq!(code, 0, "{lines:#?}");
        let tex = root.join("tex");
        assert!(tex.join("example_BaseColor.png").is_file(), "{lines:#?}");
        assert!(tex.join("example_height.png").is_file(), "{lines:#?}");
        assert!(!tex.join("example_albedo.png").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #152, #215: Export writes what the dialog shows: a preview-only
    /// output is left out, each output is at its own size times the
    /// multiplier, and the summary names every size.
    #[test]
    fn export_follows_the_graph_settings() {
        let root = temp("own-sizes");
        let graph = root.join("mix.isoline");
        std::fs::write(
            &graph,
            "#[size(64, 32)]\nout wide = uv.x\nout plain = uv.y\n#[export(false)]\nout debug = uv.x\n",
        )
        .unwrap();
        let own = isoline_lang::outputs::out_settings(
            &isoline_lang::parser::parse(&std::fs::read_to_string(&graph).unwrap()).file,
        );
        let mut s = Settings::fresh("mix", &outputs_of(&graph), &own, (16, 16), Backend::Cpu);
        s.scale = 2.0;
        let o = run(&Job::new(&graph, s.clone()));
        assert_eq!(o.code, 0, "{:#?}", o.log());
        let size = |n: &str| {
            let b = std::fs::read(root.join(format!("mix_{n}.png"))).unwrap();
            let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
            (be(16), be(20))
        };
        assert_eq!(size("wide"), (128, 64));
        assert_eq!(size("plain"), (32, 32));
        assert!(!root.join("mix_debug.png").exists());
        assert!(o.summary().contains("128×64 + 32×32"), "{}", o.summary());
        // Checking it exports it, at the dialog's size.
        s.rows[2].on = true;
        s.scale = 1.0;
        let o = run(&Job::new(&graph, s));
        assert_eq!(o.code, 0, "{:#?}", o.log());
        assert_eq!(size("debug"), (16, 16));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An unwritable folder fails the export with the build's error.
    #[test]
    fn errors_come_back() {
        let root = temp("errors");
        let graph = root.join("starter.isoline");
        std::fs::write(&graph, crate::doc::STARTER).unwrap();
        // A file where the folder should be.
        let blocker = root.join("blocked");
        std::fs::write(&blocker, "").unwrap();
        let mut s = Settings::fresh("starter", &outputs_of(&graph), &[], (32, 32), Backend::Cpu);
        s.folder = "blocked".into();
        s.remember = true;
        let o = run(&Job::new(&graph, s));
        assert_ne!(o.code, 0);
        assert!(o.files.is_empty());
        assert!(o.remembered.is_none(), "nothing remembered after a failure");
        assert!(!root.join(MANIFEST_NAME).exists());
        assert!(o.summary().starts_with("export failed"));
        assert!(
            o.log().iter().any(|l| l.contains("error")),
            "{:#?}",
            o.log()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The size fields (#148): the lock keeps the aspect as either side is
    /// typed, size presets set the longer side at the aspect, aspect
    /// presets keep the longer side, and `WxH` typed in a field sets both.
    #[test]
    fn size_fields_keep_the_aspect() {
        let mut f = SizeFields::new((1024, 1024));
        assert!(f.lock);
        assert_eq!(f.get(), Ok((1024, 1024)));
        f.set_aspect((2, 1));
        assert_eq!(f.get(), Ok((1024, 512)));
        assert_eq!(f.shown_aspect(), Some((2, 1)));
        f.set_long(2048);
        assert_eq!(f.get(), Ok((2048, 1024)));
        f.width = "300".into();
        f.width_edited();
        assert_eq!(f.get(), Ok((300, 150)));
        f.height = "400".into();
        f.height_edited();
        assert_eq!(f.get(), Ok((800, 400)));
        f.set_aspect((9, 16));
        assert_eq!(f.get(), Ok((450, 800)));
        f.set_aspect((16, 9));
        assert_eq!(f.get(), Ok((800, 450)));
        // Unlocked, a side is typed alone, and presets keep what it gives.
        f.set_lock(false);
        f.height = "200".into();
        f.height_edited();
        assert_eq!(f.get(), Ok((800, 200)));
        f.set_long(1024);
        assert_eq!(f.get(), Ok((1024, 256)));
        // Locking takes the fields' aspect.
        f.set_lock(true);
        assert_eq!(f.aspect, (4, 1));
        f.width = "64".into();
        f.width_edited();
        assert_eq!(f.get(), Ok((64, 16)));
        // `WxH` in either field.
        f.height = "2048x1024".into();
        f.height_edited();
        assert_eq!((f.get(), f.aspect), (Ok((2048, 1024)), (2, 1)));
        // Errors name the field; the other side is left alone.
        f.width = "0".into();
        f.width_edited();
        assert_eq!(f.height, "1024");
        assert!(f.get().unwrap_err().starts_with("width"));
        f.width = "20000".into();
        assert!(f.get().is_err());
        // The square presets are still square at 1:1.
        let mut sq = SizeFields::new((512, 512));
        for n in SIZES {
            sq.set_long(n);
            assert_eq!(sq.get(), Ok((n, n)));
        }
        // The dialog reads the fields into its settings.
        let mut d = Dialog::new(
            Settings::fresh("cells", &outs(), &[], (512, 256), Backend::Cpu),
            "cells".into(),
            None,
        );
        assert_eq!(
            (d.size.width.as_str(), d.size.height.as_str()),
            ("512", "256")
        );
        d.size.set_long(2048);
        d.parse_size().unwrap();
        assert_eq!(d.settings.size, (2048, 1024));
        assert_eq!(
            d.settings
                .build_args(Path::new("cells.isoline"), Path::new("out"), None)
                .size,
            Some((2048, 1024))
        );
    }

    #[test]
    fn aspects_and_pixel_counts() {
        assert_eq!(reduce((1920, 1080)), (16, 9));
        assert_eq!(reduce((0, 5)), (1, 5));
        assert_eq!(at_aspect(1024, (4, 3)), (1024, 768));
        assert_eq!(at_aspect(1024, (3, 4)), (768, 1024));
        assert_eq!(at_aspect(99999, (1, 1)), (16384, 16384));
        assert_eq!(aspect_label((2048, 1024)), "2:1");
        assert_eq!(aspect_label((1000, 333)), "3.00:1");
        assert_eq!(size_summary((2048, 1024)), "2048 × 1024 · 2:1 · 2.1 MP");
        assert_eq!(size_summary((64, 32)), "64 × 32 · 2:1 · 2048 px");
    }
}
