//! Image inputs, `image("x.png")` (docs/design/compiler.md): checking, the
//! diagnostics on the path, lowering to image passes, and thumbnails. The
//! files come from an in-memory loader; decoding real files is tested in
//! `isoline-io`, and baking them in `isoline-cpu` / `isoline-gpu`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use isoline_core::{Addr, ColorSpace, ImageData, ImageLoader, PassKind, Res, Type};
use isoline_lang::{
    Compiled, ExtraOutput, ExtraTarget, Images, Options, compile, compile_with_extra_outputs,
};

/// Images by path; records every load (path and colour space asked for).
#[derive(Default)]
struct Mem {
    files: HashMap<PathBuf, (u32, u32, u64)>,
    loads: Mutex<Vec<(PathBuf, Option<ColorSpace>)>>,
}

impl ImageLoader for Mem {
    fn load(&self, path: &Path, space: Option<ColorSpace>) -> Result<Arc<ImageData>, String> {
        self.loads.lock().unwrap().push((path.to_path_buf(), space));
        let &(w, h, hash) = self.files.get(path).ok_or("no such file")?;
        let data = (0..4 * w * h).map(|k| k as f32 / 100.0).collect();
        Ok(Arc::new(ImageData::new("ignored", w, h, data, hash)))
    }
}

fn dir() -> PathBuf {
    PathBuf::from("graphs")
}

fn mem() -> Arc<Mem> {
    let mut m = Mem::default();
    m.files.insert(dir().join("rock.png"), (8, 8, 0xaaaa));
    m.files.insert(dir().join("tex/h.exr"), (6, 4, 0xbbbb));
    Arc::new(m)
}

fn opts(loader: Arc<Mem>) -> Options {
    Options {
        width: 32,
        height: 32,
        images: Images::new(Some(dir()), loader),
        ..Options::default()
    }
}

fn clean(src: &str, loader: Arc<Mem>) -> Compiled {
    let c = compile(src, &opts(loader));
    assert!(!c.has_errors(), "{src}: {:?}", c.diagnostics);
    c
}

fn codes(c: &Compiled) -> Vec<&str> {
    c.diagnostics.iter().map(|d| d.code).collect()
}

#[test]
fn an_image_is_a_colour_field_read_from_an_image_pass() {
    let c = clean("out o = image(\"rock.png\")", mem());
    assert_eq!(c.outputs, [("o".to_string(), Type::Color)]);
    let s = c.staged.unwrap();
    assert_eq!(s.passes.len(), 1);
    let p = &s.passes[0];
    assert!(matches!(&p.kind, PassKind::Image(d) if d.width == 8 && d.hash == 0xaaaa));
    // Named as written, on its own grid, wrapped (the graph tiles).
    assert_eq!(p.name, "rock.png");
    assert_eq!(
        (p.res, p.addr, p.channels),
        (Res::Size(8, 8), Addr::Wrap, 4)
    );
    assert_eq!(s.main.outputs[0].regs.len(), 4);
    // The content hash is in the IR text, which build stamps hash.
    assert!(s.to_string().contains("image 000000000000aaaa"), "{s}");
    // `program` stays the final stage, like any graph with passes.
    assert_eq!(c.program.unwrap(), s.main);
    assert_eq!(c.images.len(), 1);
    assert_eq!(c.images[0].path, dir().join("rock.png"));
}

#[test]
fn paths_are_relative_to_the_graph() {
    let m = mem();
    clean("out o = image(\"tex/h.exr\").r", m.clone());
    let abs = std::env::temp_dir().join("abs.png");
    let c = compile(
        &format!("out o = image({:?})", abs.to_string_lossy()),
        &opts(m.clone()),
    );
    assert_eq!(codes(&c), ["E0227"]);
    let loads = m.loads.lock().unwrap();
    assert_eq!(loads[0].0, dir().join("tex/h.exr"));
    // An absolute path is used as written.
    assert_eq!(loads[1].0, abs);
}

#[test]
fn the_colour_space_reaches_the_loader() {
    let m = mem();
    clean(
        "let a = image(\"rock.png\")\nlet b = image(\"rock.png\", space=linear)\nlet c = image(\"rock.png\", space=srgb)\nout o = a + b + c",
        m.clone(),
    );
    let spaces: Vec<_> = m.loads.lock().unwrap().iter().map(|l| l.1).collect();
    assert_eq!(
        spaces,
        [None, Some(ColorSpace::Linear), Some(ColorSpace::Srgb)]
    );
}

#[test]
fn the_same_image_is_read_once_and_is_one_pass() {
    let m = mem();
    let c = clean(
        "let a = image(\"rock.png\")\nlet b = image(\"rock.png\", p=uv * 2.0)\nout o = a + b",
        m.clone(),
    );
    assert_eq!(m.loads.lock().unwrap().len(), 1);
    assert_eq!(c.staged.unwrap().passes.len(), 1);
    // Another addressing is another pass over the same image.
    let c = clean(
        "let a = image(\"rock.png\")\nlet b = image(\"rock.png\", addr=clamp)\nout o = a + b",
        mem(),
    );
    let s = c.staged.unwrap();
    let addrs: Vec<_> = s.passes.iter().map(|p| p.addr).collect();
    assert_eq!(addrs, [Addr::Wrap, Addr::Clamp]);
}

#[test]
fn addressing_follows_tiling_unless_given() {
    let addr = |src: &str| clean(src, mem()).staged.unwrap().passes[0].addr;
    assert_eq!(addr("out o = image(\"rock.png\")"), Addr::Wrap);
    assert_eq!(
        addr("set tile = false\nout o = image(\"rock.png\")"),
        Addr::Clamp
    );
    assert_eq!(addr("out o = image(\"rock.png\", addr=clamp)"), Addr::Clamp);
    assert_eq!(
        addr("set tile = false\nout o = image(\"rock.png\", addr=wrap)"),
        Addr::Wrap
    );
}

#[test]
fn a_missing_file_is_an_error_on_its_path() {
    let src = "let a = 1.0\nout o = image(\"gone.png\") * a";
    let c = compile(src, &opts(mem()));
    assert_eq!(codes(&c), ["E0227"]);
    let d = &c.diagnostics[0];
    assert_eq!(d.message, "cannot read image `gone.png`");
    let label = d.primary.as_ref().unwrap();
    assert_eq!(
        &src[label.span.start as usize..label.span.end as usize],
        "\"gone.png\""
    );
    assert_eq!(label.message, "no such file");
    assert!(
        d.notes.iter().any(|n| n.contains("graph's folder")),
        "{:?}",
        d.notes
    );
    assert!(c.staged.is_none());
    // It is still listed, so a watcher sees it appear.
    assert_eq!(c.images.len(), 1);
    assert!(c.images[0].data.is_none());
    // Read twice, it is reported once.
    let c = compile(
        "out o = image(\"gone.png\") + image(\"gone.png\")",
        &opts(mem()),
    );
    assert_eq!(codes(&c), ["E0227"]);
}

#[test]
fn without_a_loader_images_are_errors_and_plain_checks_skip_them() {
    let src = "out o = image(\"rock.png\")";
    let c = compile(src, &Options::default());
    assert_eq!(codes(&c), ["E0227"]);
    assert_eq!(
        c.diagnostics[0].primary.as_ref().unwrap().message,
        "image inputs are not available here"
    );
    // `check` (names and types only) neither reads nor complains.
    let parsed = isoline_lang::parser::parse(src);
    let (checked, diags) = isoline_lang::check::check(&parsed.file, &[]);
    assert!(diags.is_empty(), "{diags:?}");
    assert_eq!(checked.outputs[0].ty, Type::Color);
    // The stub loader compiles without touching the disk.
    let c = compile(
        src,
        &Options {
            images: Images::stub(),
            ..Options::default()
        },
    );
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
}

#[test]
fn strings_are_only_paths() {
    let c = compile("out o = image(uv.x)", &opts(mem()));
    assert_eq!(codes(&c), ["E0311"]);
    assert_eq!(
        c.diagnostics[0].message,
        "`path` of `image` must be a string"
    );
    let c = compile("out o = perlin(\"rock.png\")", &opts(mem()));
    assert_eq!(codes(&c), ["E0311"]);
    assert_eq!(
        c.diagnostics[0].message,
        "expected `vec2` for `p` of `perlin`, found a string"
    );
    let c = compile("out o = image(\"rock.png\").at(\"x\")", &opts(mem()));
    assert!(codes(&c).contains(&"E0311"), "{:?}", c.diagnostics);
    let c = compile("out o = image(\"\")", &opts(mem()));
    assert_eq!(
        c.diagnostics[0].primary.as_ref().unwrap().message,
        "an empty path"
    );
}

#[test]
fn image_reads_work_in_lets_blocks_fns_and_at() {
    let src = "fn tex(q: vec2) -> color = image(\"rock.png\", p=q)\nblock b(s: float = 2.0) -> c: color {\n    image(\"rock.png\", p=uv * s)\n}\nlet h = image(\"tex/h.exr\", space=linear).r\nout o = tex(uv) + b + image(\"rock.png\").at(uv + h)";
    let c = clean(src, mem());
    let s = c.staged.unwrap();
    // `rock.png` (wrap) and `h.exr`: two passes, however often they are read.
    assert_eq!(s.passes.len(), 2, "{s}");
    assert!(s.main.ops.iter().filter(|o| o.pass().is_some()).count() > 8);
}

#[test]
fn derivatives_of_an_image_step_at_least_one_texel() {
    // `normal_from_height` of an image read uses the image's texel (1/6 ×
    // 1/4 here), not the bake's (1/32), as for a pass (docs/design/passes.md).
    let c = clean("out n = normal_from_height(image(\"tex/h.exr\").r)", mem());
    let text = c.staged.unwrap().to_string();
    assert!(text.contains("0.16666667"), "{text}");
    assert!(text.contains("0.25"), "{text}");
}

#[test]
fn thumbnails_show_values_that_read_images() {
    let src = "let t = image(\"rock.png\")\npass p = t.r\nlet q = p * 2.0\nout o = t + q";
    let pick = |_: &[isoline_lang::BlockInfo]| {
        ["t", "q"]
            .iter()
            .map(|n| ExtraOutput {
                name: n.to_string(),
                target: ExtraTarget::Let(n.to_string()),
            })
            .collect()
    };
    let (c, extra) = compile_with_extra_outputs(src, &opts(mem()), (8, 8), pick);
    assert!(!c.has_errors(), "{:?}", c.diagnostics);
    let extra = extra.unwrap();
    // Both are kept: `t` reads only the image, and `q` reads a computed
    // pass, which the thumbnail program carries (#79).
    for s in [&extra.program, &extra.gpu_program] {
        let names: Vec<_> = s.main.outputs.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, ["t", "q"]);
        assert!(
            s.passes
                .iter()
                .any(|p| matches!(p.kind, PassKind::Image(_)))
        );
        assert!(s.passes.iter().any(|p| matches!(p.kind, PassKind::Eval(_))));
    }
}

#[test]
fn image_calls_format_unchanged() {
    let src = "let t = image(\"tex/rock.png\", p=uv * 2.0, space=linear, addr=clamp)\nout o = t\n";
    assert_eq!(isoline_lang::fmt::format(src).unwrap(), src);
    let escaped = "out o = image(\"a \\\"b\\\".png\")\n";
    assert_eq!(isoline_lang::fmt::format(escaped).unwrap(), escaped);
}
