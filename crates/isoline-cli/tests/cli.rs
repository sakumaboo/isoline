//! End-to-end tests of the `isoline` binary: exit codes and files written.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_isoline"));
    c.env("NO_COLOR", "1");
    c
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A fresh, empty scratch directory for one test.
fn scratch(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("isoline-cli-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn run(c: &mut Command) -> (i32, String, String) {
    let Output {
        status,
        stdout,
        stderr,
    } = c.output().unwrap();
    (
        status.code().unwrap_or(-1),
        String::from_utf8_lossy(&stdout).into_owned(),
        String::from_utf8_lossy(&stderr).into_owned(),
    )
}

#[test]
fn build_writes_every_output() {
    let out = scratch("build");
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(root().join("examples/bricks.isoline"))
        .args(["--size", "32", "--backend", "cpu", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    for o in ["height", "normal", "albedo", "orm"] {
        assert!(out.join(format!("bricks_{o}.png")).is_file(), "missing {o}");
    }
    assert!(err.contains("compiled") && err.contains("wrote"), "{err}");
}

#[test]
fn build_only_exr_and_params() {
    let out = scratch("exr");
    let (code, stdout, err) = run(bin()
        .arg("build")
        .arg(root().join("examples/cells.isoline"))
        .args([
            "--size",
            "16x8",
            "--backend",
            "cpu",
            "--format",
            "exr",
            "--only",
            "height,albedo",
        ])
        .args(["--param", "scale=3", "--message-format", "json", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    assert!(out.join("cells_height.exr").is_file());
    assert!(out.join("cells_albedo.exr").is_file());
    assert!(!out.join("cells_normal.exr").exists());
    let artifacts = stdout
        .lines()
        .filter(|l| l.contains("\"type\":\"artifact\""))
        .count();
    assert_eq!(artifacts, 2, "{stdout}");
    assert!(stdout.lines().last().unwrap().contains("\"success\":true"));
}

#[test]
fn vector_and_colour_param_overrides() {
    let dir = scratch("vecparams");
    let g = dir.join("tint.isoline");
    std::fs::write(
        &g,
        "param offset = vec2(0.0, 0.0) in -1.0..1.0\nparam tint: color = #ffcd75\nout albedo = tint * perlin(uv + offset, freq=4)\n",
    )
    .unwrap();
    let build = |name: &str, args: &[&str]| {
        let out = dir.join(name);
        let (code, _, err) = run(bin()
            .arg("build")
            .arg(&g)
            .args(["--size", "8", "--backend", "cpu", "--out"])
            .arg(&out)
            .args(args));
        (code, std::fs::read(out.join("tint_albedo.png")).ok(), err)
    };
    let (code, plain, err) = build("plain", &[]);
    assert_eq!(code, 0, "{err}");
    let (code, moved, err) = build("moved", &["--param", "offset=0.5,0.25"]);
    assert_eq!(code, 0, "{err}");
    let (code, red, err) = build("red", &["--param", "tint=#ff0000"]);
    assert_eq!(code, 0, "{err}");
    assert_ne!(plain, moved, "the offset override changes the image");
    assert_ne!(plain, red, "the tint override changes the image");
    // The wrong number of components is a diagnostic; bad text is a usage error.
    let (code, _, err) = build("bad", &["--param", "offset=1,2,3"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("error[E0308]"), "{err}");
    let (code, _, err) = build("bad2", &["--param", "tint=#ffcd7"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("not a colour literal"), "{err}");
    // The manifest takes arrays and strings.
    let manifest = |params: &str| {
        std::fs::write(
            dir.join("isoline.toml"),
            format!("[defaults]\nsize = 8\nbackend = \"cpu\"\n\n[[target]]\ngraph = \"tint.isoline\"\nout_dir = \"m\"\nparams = {{ {params} }}\n"),
        )
        .unwrap();
        run(bin().current_dir(&dir).args(["build", "--force"]))
    };
    let (code, _, err) = manifest("offset = [0.5, 0.25], tint = \"#ff0000\"");
    assert_eq!(code, 0, "{err}");
    let both = std::fs::read(dir.join("m/tint_albedo.png")).unwrap();
    let (code, _, err) = manifest("offset = \"0.5,0.25\", tint = \"#f00\"");
    assert_eq!(code, 0, "{err}");
    assert_eq!(std::fs::read(dir.join("m/tint_albedo.png")).unwrap(), both);
    assert_ne!(Some(both), plain);
    let (code, _, err) = manifest("tint = \"#ff\"");
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("manifest param `tint`"), "{err}");
}

#[test]
fn check_reports_errors_with_exit_code_1() {
    let dir = scratch("check");
    let f = dir.join("bad.isoline");
    std::fs::write(&f, "let w = fbm(uv, freq=4, octave=5)\nout o = w\n").unwrap();
    let (code, _, err) = run(bin().arg("check").arg(&f));
    assert_eq!(code, 1);
    assert!(err.contains("error[E0203]"), "{err}");
    assert!(err.contains("did you mean `octaves`?"), "{err}");
    // A graph with errors is not baked and nothing is written.
    let (code, _, _) = run(bin().arg("build").arg(&f).arg("--out").arg(dir.join("o")));
    assert_eq!(code, 1);
    assert!(!dir.join("o").join("bad_o.png").exists());
}

#[test]
fn usage_and_io_errors() {
    let (code, _, _) = run(bin().args(["build", "--size", "0"]));
    assert_eq!(code, 2, "invalid size is a usage error");
    let (code, _, _) = run(bin().args(["check", "does/not/exist.isoline"]));
    assert_eq!(code, 3, "missing file is an I/O error");
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(root().join("examples/tiles.isoline"))
        .args(["--only", "nope", "--out"])
        .arg(scratch("only")));
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("outputs: mask, sdf, albedo"), "{err}");
}

#[test]
fn init_then_build_from_manifest() {
    let dir = scratch("init");
    let (code, _, err) = run(bin().arg("init").arg(&dir));
    assert_eq!(code, 0, "{err}");
    assert!(dir.join("isoline.toml").is_file());
    // Re-running refuses to overwrite.
    let (code, _, _) = run(bin().arg("init").arg(&dir));
    assert_eq!(code, 3);
    // `build` with no paths finds the manifest by searching upwards.
    let sub = dir.join("graphs");
    let (code, _, err) =
        run(bin()
            .current_dir(&sub)
            .args(["build", "--size", "32", "--backend", "cpu"]));
    assert_eq!(code, 0, "{err}");
    let out = dir.join("out");
    assert!(out.join("example_height.png").is_file(), "{err}");
    assert!(
        out.join("example_BaseColor.png").is_file(),
        "per-output file name from the manifest"
    );
    // Manifest params and per-output formats.
    std::fs::write(
        dir.join("isoline.toml"),
        "[defaults]\nsize = 16\nbackend = \"cpu\"\n\n[[target]]\ngraph = \"graphs/example.isoline\"\nparams = { scale = 3 }\nonly = [\"height\"]\n  [target.outputs.height]\n  format = \"exr\"\n",
    )
    .unwrap();
    let (code, _, err) = run(bin().current_dir(&dir).arg("build"));
    assert_eq!(code, 0, "{err}");
    assert!(out.join("example_height.exr").is_file(), "{err}");
    // Bad manifests are usage errors.
    std::fs::write(dir.join("isoline.toml"), "[defaults]\nsise = 3\n").unwrap();
    let (code, _, err) = run(bin().current_dir(&dir).arg("build"));
    assert_eq!(code, 2, "{err}");
}

/// `isoline build FILE` inside a project bakes a graph the manifest has a
/// target for as that target (#141): its file names, size and folder, with
/// the flags given on top. A graph with no target gets the defaults.
#[test]
fn building_a_file_uses_its_manifest_target() {
    let dir = scratch("file-target");
    let (code, _, err) = run(bin().arg("init").arg(&dir));
    assert_eq!(code, 0, "{err}");
    std::fs::write(
        dir.join("isoline.toml"),
        "[defaults]\nsize = 16\nbackend = \"cpu\"\n\n[[target]]\ngraph = \"graphs/example.isoline\"\nsize = 24\n  [target.outputs.albedo]\n  file = \"example_BaseColor.png\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("graphs/other.isoline"),
        "out a = fbm(uv, freq=4)\n",
    )
    .unwrap();
    let out = dir.join("out");
    // From the project's root, and from below it with a different spelling.
    for (cwd, file) in [
        (dir.clone(), "graphs/example.isoline"),
        (dir.join("graphs"), "./../graphs/example.isoline"),
    ] {
        let _ = std::fs::remove_dir_all(&out);
        let (code, _, err) = run(bin()
            .current_dir(&cwd)
            .args(["build", file, "--param", "scale=3"]));
        assert_eq!(code, 0, "{err}");
        assert!(out.join("example_BaseColor.png").is_file(), "{err}");
        assert!(!out.join("example_albedo.png").exists(), "{err}");
        assert_eq!(
            png_size(&out.join("example_height.png")),
            (24, 24),
            "the target's size"
        );
    }
    // Flags still win over the target.
    let (code, _, err) = run(bin().current_dir(&dir).args([
        "build",
        "graphs/example.isoline",
        "--size",
        "8",
        "--force",
    ]));
    assert_eq!(code, 0, "{err}");
    assert_eq!(png_size(&out.join("example_height.png")), (8, 8));
    // A graph the manifest doesn't list: the defaults.
    let (code, _, err) = run(bin()
        .current_dir(&dir)
        .args(["build", "graphs/other.isoline"]));
    assert_eq!(code, 0, "{err}");
    assert_eq!(png_size(&dir.join("out/other_a.png")), (16, 16));
}

/// A PNG's width and height, from its IHDR chunk.
fn png_size(p: &Path) -> (u32, u32) {
    let b = std::fs::read(p).unwrap();
    let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    (be(16), be(20))
}

#[test]
fn incremental_builds_skip_fresh_targets() {
    let dir = scratch("incremental");
    let g = dir.join("g.isoline");
    std::fs::write(&g, "param k = 3\nout a = fbm(uv, freq=k)\n").unwrap();
    let build = |extra: &[&str]| {
        let mut c = bin();
        c.arg("build")
            .arg(&g)
            .args(["--size", "16", "--backend", "cpu", "--out"])
            .arg(dir.join("out"))
            .args(extra);
        run(&mut c)
    };
    let (code, _, err) = build(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("baked"), "{err}");
    let (_, _, err) = build(&[]);
    assert!(err.contains("fresh") && !err.contains("baked"), "{err}");
    // A param override changes the program, so the target is stale.
    let (_, _, err) = build(&["--param", "k=5"]);
    assert!(err.contains("baked"), "{err}");
    // So does an edit, a missing output file, or --force.
    let (_, _, err) = build(&["--param", "k=5"]);
    assert!(err.contains("fresh"), "{err}");
    std::fs::write(&g, "param k = 3\nout a = fbm(uv, freq=k) * 0.5\n").unwrap();
    let (_, _, err) = build(&[]);
    assert!(err.contains("baked"), "{err}");
    std::fs::remove_file(dir.join("out/g_a.png")).unwrap();
    let (_, _, err) = build(&[]);
    assert!(err.contains("baked"), "{err}");
    let (_, _, err) = build(&["--force"]);
    assert!(err.contains("baked"), "{err}");
}

#[test]
fn fmt_rewrites_and_checks() {
    let dir = scratch("fmt");
    let f = dir.join("a.isoline");
    std::fs::write(&f, "let  a=fbm(uv,freq = 3)\nout o=a // keep\n").unwrap();
    let (code, _, err) = run(bin().args(["fmt", "--check"]).arg(&dir));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("needs fmt"), "{err}");
    let (code, _, err) = run(bin().arg("fmt").arg(&f));
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "let a = fbm(uv, freq=3)\nout o = a // keep\n"
    );
    let (code, _, err) = run(bin().args(["fmt", "--check"]).arg(&f));
    assert_eq!(code, 0, "{err}");
    std::fs::write(&f, "let = 1\n").unwrap();
    let (code, _, err) = run(bin().arg("fmt").arg(&f));
    assert_eq!(code, 1, "{err}");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "let = 1\n");
}

#[test]
fn fmt_rewrites_paths() {
    let dir = scratch("fmt-paths");
    let f = dir.join("a.isoline");
    std::fs::write(
        &f,
        "let a = image(\"art/rock.png\")
out o = a
",
    )
    .unwrap();
    let (code, _, err) = run(bin().args(["fmt", "--paths", "absolute"]).arg(&f));
    assert_eq!(code, 0, "{err}");
    let abs = isoline_lang::paths::normalise(&dir.join("art/rock.png").to_string_lossy());
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        format!(
            "let a = image(\"{abs}\")
out o = a
"
        )
    );
    let (code, _, err) = run(bin().args(["fmt", "--paths", "relative"]).arg(&f));
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read_to_string(&f).unwrap(),
        "let a = image(\"art/rock.png\")
out o = a
"
    );
}

#[test]
fn examples_are_formatted() {
    let (code, _, err) = run(bin().args(["fmt", "--check"]).arg(root().join("examples")));
    assert_eq!(code, 0, "run `isoline fmt examples`: {err}");
}

#[test]
fn check_seams() {
    let dir = scratch("seams");
    std::fs::write(dir.join("ok.isoline"), "out a = fbm(uv, freq=3)\n").unwrap();
    let (code, _, err) = run(bin().args(["check", "--seams"]).arg(&dir));
    assert_eq!(code, 0, "{err}");
    std::fs::write(dir.join("ramp.isoline"), "out a = uv.x\n").unwrap();
    let (code, _, err) = run(bin().args(["check", "--seams"]).arg(&dir));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("output `a` jumps by"), "{err}");
}

/// #148: `check --seams --size WxH` measures seams at a non-square size,
/// and says the size in JSON; `--size` needs `--seams`.
#[test]
fn check_seams_non_square() {
    let dir = scratch("seams-wide");
    let g = dir.join("wide.isoline");
    std::fs::write(
        &g,
        "pass p = fbm(uv, freq=3) with res=auto
out a = blur(p, 0.05)
",
    )
    .unwrap();
    let (code, out, err) = run(bin()
        .args([
            "check",
            "--seams",
            "--size",
            "96x48",
            "--message-format",
            "json",
        ])
        .arg(&g));
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("\"size\":[96,48]") && out.contains("\"tiles\":true"),
        "{out}"
    );
    std::fs::write(
        &g,
        "out a = uv.y
",
    )
    .unwrap();
    let (code, _, err) = run(bin().args(["check", "--seams", "--size", "32x64"]).arg(&g));
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("output `a` jumps by"), "{err}");
    let (code, _, _) = run(bin().args(["check", "--size", "32x64"]).arg(&g));
    assert_eq!(code, 2, "--size without --seams");
}

/// #148: a manifest target's non-square `size` bakes W×H files.
#[test]
fn build_non_square_target() {
    let dir = scratch("wide-target");
    std::fs::write(
        dir.join("wide.isoline"),
        "out a = fbm(uv, freq=3)
out c = vec3(uv.x, uv.y, 0.5)
",
    )
    .unwrap();
    std::fs::write(
        dir.join("isoline.toml"),
        "[[target]]
graph = \"wide.isoline\"
size = \"64x32\"
backend = \"cpu\"
out_dir = \"out\"
",
    )
    .unwrap();
    let (code, _, err) = run(bin().arg("build").current_dir(&dir));
    assert_eq!(code, 0, "{err}");
    for name in ["a", "c"] {
        let png = std::fs::read(dir.join(format!("out/wide_{name}.png"))).unwrap();
        let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((dim(16), dim(20)), (64, 32), "{name}");
    }
}

/// #152, #215: a preview-only output is skipped, each output bakes at its
/// own `#[size]`, `--scale` multiplies every size, and `--only` and the
/// manifest override the graph.
#[test]
fn build_per_output_export_and_size() {
    let dir = scratch("per-output");
    let g = dir.join("mix.isoline");
    std::fs::write(
        &g,
        "#[size(64, 32)]
out wide = fbm(uv, freq=3)
out plain = uv.x
#[export(false)]
out debug = uv.y
",
    )
    .unwrap();
    let built = |args: &[&str], out: &str| {
        let (code, stdout, err) = run(bin()
            .arg("build")
            .arg(&g)
            .args(["--backend", "cpu", "--size", "16", "--out"])
            .arg(dir.join(out))
            .args(args));
        assert_eq!(code, 0, "{err}");
        let mut got: Vec<(String, (u32, u32))> = std::fs::read_dir(dir.join(out))
            .unwrap()
            .filter_map(|e| {
                let p = e.unwrap().path();
                let name = p.file_name()?.to_str()?.strip_suffix(".png")?.to_string();
                Some((name, png_size(&p)))
            })
            .collect();
        got.sort();
        (got, stdout)
    };
    let s = |n: &str, w, h| (n.to_string(), (w, h));
    // The graph: `debug` is preview-only, `wide` has its own size.
    let (got, _) = built(&[], "a");
    assert_eq!(got, [s("mix_plain", 16, 16), s("mix_wide", 64, 32)]);
    // The multiplier keeps the ratios.
    let (got, _) = built(&["--scale", "0.5"], "b");
    assert_eq!(got, [s("mix_plain", 8, 8), s("mix_wide", 32, 16)]);
    let (got, _) = built(&["--scale", "2"], "c");
    assert_eq!(got, [s("mix_plain", 32, 32), s("mix_wide", 128, 64)]);
    // `--only` names a preview-only output too.
    let (got, _) = built(&["--only", "debug,wide"], "d");
    assert_eq!(got, [s("mix_debug", 16, 16), s("mix_wide", 64, 32)]);
    // JSON reports each output's own size.
    let (_, out) = built(&["--message-format", "json", "--force"], "a");
    let sizes: Vec<(String, u64, u64)> = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "artifact")
        .map(|v| {
            (
                v["output"].as_str().unwrap().to_string(),
                v["width"].as_u64().unwrap(),
                v["height"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        sizes,
        [("wide".to_string(), 64, 32), ("plain".to_string(), 16, 16)]
    );
    // A bad factor is a usage error.
    let (code, _, err) = run(bin().arg("build").arg(&g).args(["--scale", "0"]));
    assert_eq!(code, 2, "{err}");

    // The manifest overrides the graph: its `only`, and a per-output size.
    std::fs::write(
        dir.join("isoline.toml"),
        "[[target]]
graph = \"mix.isoline\"
size = 16
backend = \"cpu\"
out_dir = \"m\"
only = [\"plain\", \"debug\"]

[target.outputs.plain]
size = \"8x4\"
",
    )
    .unwrap();
    let (code, _, err) = run(bin().arg("build").current_dir(&dir));
    assert_eq!(code, 0, "{err}");
    let m = |n: &str| dir.join(format!("m/mix_{n}.png"));
    assert_eq!(png_size(&m("plain")), (8, 4));
    assert_eq!(png_size(&m("debug")), (16, 16));
    assert!(!m("wide").exists());
    // `--scale` applies to the manifest's sizes as well.
    let (code, _, err) = run(bin()
        .args(["build", "--force", "--scale", "4"])
        .current_dir(&dir));
    assert_eq!(code, 0, "{err}");
    assert_eq!(png_size(&m("plain")), (32, 16));
    assert_eq!(png_size(&m("debug")), (64, 64));

    // Every output preview-only: nothing to export, and no error.
    let only = dir.join("previews.isoline");
    std::fs::write(&only, "#[export(false)]\nout a = uv.x\n").unwrap();
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&only)
        .args(["--backend", "cpu", "--size", "8", "--out"])
        .arg(dir.join("none")));
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("preview-only"), "{err}");
    assert!(!dir.join("none/previews_a.png").exists());
}

/// #152, #215: `check --seams` skips preview-only outputs and measures each
/// output at its own size.
#[test]
fn check_seams_per_output() {
    let dir = scratch("seams-per-output");
    let g = dir.join("s.isoline");
    std::fs::write(
        &g,
        "#[size(64, 32)]
out wide = fbm(uv, freq=3)
#[export(false)]
out ramp = uv.x
",
    )
    .unwrap();
    let (code, out, err) = run(bin()
        .args(["check", "--seams", "--message-format", "json"])
        .arg(&g));
    assert_eq!(code, 0, "the preview-only ramp is not checked: {err}");
    let v: serde_json::Value = out
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["type"] == "checked")
        .unwrap();
    let seams = v["seams"].as_array().unwrap();
    assert_eq!(seams.len(), 1, "{v}");
    assert_eq!(seams[0]["output"], "wide");
    assert_eq!(seams[0]["size"], serde_json::json!([64, 32]));
    assert_eq!(v["outputs"][1]["export"], false);
    assert_eq!(v["outputs"][0]["size"], serde_json::json!([64, 32]));
}

#[test]
fn ir_and_nodes() {
    let (code, out, _) = run(bin()
        .arg("ir")
        .arg(root().join("examples/cells.isoline"))
        .args(["--emit", "wgsl"]));
    assert_eq!(code, 0);
    assert!(out.contains("@compute @workgroup_size(8, 8, 1)") && out.contains("fn n_worley"));
    let (code, out, _) = run(bin().arg("ir").arg(root().join("examples/tiles.isoline")));
    assert_eq!(code, 0);
    assert!(
        out.contains("coord.u") && out.contains("out albedo: color"),
        "{out}"
    );
    let (code, out, _) = run(bin().args(["nodes", "smooth_union"]));
    assert_eq!(code, 0);
    assert!(
        out.contains("smooth_union(a: sdf, b: sdf, k: float = 0.05) -> sdf"),
        "{out}"
    );
    let (code, _, err) = run(bin().args(["nodes", "smoth_union"]));
    assert_eq!(code, 2);
    assert!(err.contains("did you mean `smooth_union`?"));
    // #166: an operator symbol lists its operator nodes, as the editor's
    // add-node list does.
    let (code, out, _) = run(bin().args(["nodes", "--search", "-"]));
    assert_eq!(code, 0);
    let sub = out.find("a - b    subtract").expect(&out);
    assert!(
        out.find("-a       negate").is_some_and(|n| n > sub),
        "{out}"
    );
    let (code, out, _) = run(bin().args(["nodes", "--search", "%", "--json"]));
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v[0]["name"], "mod");
    assert_eq!(v[0]["category"], "operator");
}

#[test]
fn errors_inside_block_bodies_have_exact_spans() {
    let dir = scratch("block-spans");
    let f = dir.join("blocks.isoline");
    let src = "param gap = 0.03\n\nblock mask(d = 1.0) -> m {\n    let a = fbm(uv, freq=4, octave=5) * d\n    a + gap\n}\n\nout o = mask\n";
    std::fs::write(&f, src).unwrap();
    // Human output: `file:line:col` of each error, in the body.
    let (code, _, err) = run(bin().arg("check").arg(&f));
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("error[E0203]") && err.contains("blocks.isoline:4:29]"),
        "{err}"
    );
    assert!(
        err.contains("error[E0214]") && err.contains("blocks.isoline:5:9]"),
        "{err}"
    );
    // `isoline ir` reports the same errors and emits nothing.
    let (code, out, ir_err) = run(bin().arg("ir").arg(&f));
    assert_eq!(code, 1, "{ir_err}");
    assert!(out.is_empty(), "{out}");
    assert!(ir_err.contains("blocks.isoline:4:29]") && ir_err.contains("blocks.isoline:5:9]"));
    // JSON: 1-based line/column and byte offsets of the primary labels.
    let (code, stdout, _) = run(bin().args(["check", "--message-format", "json"]).arg(&f));
    assert_eq!(code, 1);
    let diags: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .filter(|v: &serde_json::Value| v["type"] == "diagnostic")
        .collect();
    let at = |code: &str| {
        let d = diags.iter().find(|d| d["code"] == code).unwrap();
        let p = &d["primary"];
        let (s, e) = (
            p["byte_start"].as_u64().unwrap(),
            p["byte_end"].as_u64().unwrap(),
        );
        (
            p["line"].as_u64().unwrap(),
            p["column"].as_u64().unwrap(),
            p["end_column"].as_u64().unwrap(),
            &src[s as usize..e as usize],
        )
    };
    assert_eq!(diags.len(), 2, "{stdout}");
    assert_eq!(at("E0203"), (4, 29, 35, "octave"));
    assert_eq!(at("E0214"), (5, 9, 12, "gap"));
    // E0214's secondary label points at the top-level param.
    let e0214 = diags.iter().find(|d| d["code"] == "E0214").unwrap();
    assert_eq!(e0214["secondary"][0]["line"], 1);
    assert_eq!(e0214["secondary"][0]["column"], 7);
}

/// #66: targets of one graph that differ only in non-structural params share
/// one GPU pipeline in a single `isoline build` run.
#[test]
fn targets_share_a_gpu_pipeline() {
    let dir = scratch("pipelines");
    std::fs::write(
        dir.join("g.isoline"),
        "param gap = 0.03 in 0.0..0.1\nparam o: int = 3\nout m = bricks(uv, rows=4, cols=2, gap=gap) |> fill(soft=0.004)\nout n = fbm(uv, freq=4, octaves=o)\n",
    )
    .unwrap();
    let target = |out: &str, params: &str| {
        format!("[[target]]\ngraph = \"g.isoline\"\nout_dir = \"{out}\"\nparams = {{ {params} }}\n")
    };
    let pipelines = |targets: &[String]| -> Option<u64> {
        std::fs::write(
            dir.join("isoline.toml"),
            format!(
                "[defaults]\nsize = 16\nbackend = \"auto\"\n\n{}",
                targets.concat()
            ),
        )
        .unwrap();
        let (code, out, err) =
            run(bin()
                .current_dir(&dir)
                .args(["build", "--force", "--message-format", "json"]));
        assert_eq!(code, 0, "{err}");
        let line = out
            .lines()
            .find(|l| l.contains("\"build-finished\""))
            .unwrap_or_else(|| panic!("no build-finished in {out}"));
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        // Baked on the CPU (no GPU here): nothing to count.
        out.contains("\"backend\":\"gpu\"")
            .then(|| v["gpu_pipelines"].as_u64().unwrap())
    };
    let gaps: Vec<String> = ["0.01", "0.05", "0.09"]
        .iter()
        .enumerate()
        .map(|(i, g)| target(&format!("a{i}"), &format!("gap = {g}")))
        .collect();
    let Some(n) = pipelines(&gaps) else {
        eprintln!("targets_share_a_gpu_pipeline: SKIPPED, baked on the CPU");
        return;
    };
    assert_eq!(n, 1, "three gaps, one structure");
    // `octaves` is structural: a second value is a second pipeline.
    let mixed = [
        target("b0", "gap = 0.02, o = 3"),
        target("b1", "gap = 0.06, o = 5"),
    ];
    assert_eq!(pipelines(&mixed), Some(2));
    // The images still differ by gap.
    let a = std::fs::read(dir.join("a0/g_m.png")).unwrap();
    let b = std::fs::read(dir.join("a2/g_m.png")).unwrap();
    assert_ne!(a, b);
}

/// Graphs with passes (docs/design/passes.md) bake through their stages on
/// either backend (`--backend gpu` is skipped without a GPU adapter).
#[test]
fn pass_graphs_bake_on_either_backend() {
    let graph = root().join("examples/blur.isoline");
    for backend in ["cpu", "auto", "gpu"] {
        let out = scratch(&format!("passes-{backend}"));
        let (code, _, err) = run(bin()
            .arg("build")
            .arg(&graph)
            .args(["--size", "32", "--backend", backend, "--out"])
            .arg(&out));
        if backend == "gpu" && code != 0 && err.contains("adapter") {
            eprintln!("pass_graphs_bake_on_either_backend: gpu SKIPPED: {err}");
            continue;
        }
        assert_eq!(code, 0, "{backend}: {err}");
        assert!(err.contains("3 outputs · 3 passes ·"), "{err}");
        assert!(!err.contains("cannot bake"), "{err}");
        if backend == "cpu" {
            assert!(err.contains("cpu · 32×32"), "{err}");
        }
        for o in ["height", "normal", "albedo"] {
            assert!(out.join(format!("blur_{o}.png")).is_file(), "missing {o}");
        }
    }
}

#[test]
fn ir_and_check_show_passes() {
    let graph = root().join("examples/blur.isoline");
    let (code, out, _) = run(bin().arg("ir").arg(&graph));
    assert_eq!(code, 0);
    assert!(
        out.starts_with("pass 0 · mask · 256² wrap · eval\n"),
        "{out}"
    );
    assert!(
        out.contains("pass 2 · soft · auto wrap · eval ← pass 1\n"),
        "{out}"
    );
    assert!(
        out.contains("\nmain\n") && out.contains("load p2.0"),
        "{out}"
    );
    // One shader per stage: three passes, then main.
    let (code, out, err) = run(bin().arg("ir").arg(&graph).args(["--emit", "wgsl"]));
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.matches("@compute").count(), 4, "{out}");
    assert!(out.starts_with("// ==== pass 0 · mask ===="), "{out}");
    assert!(out.contains("// ==== main ===="), "{out}");
    assert!(out.contains("texture_storage_2d<r32float, write>"), "{out}");
    let (code, _, err) = run(bin().args(["check", "--seams"]).arg(&graph));
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("3 outputs · 3 passes ·"), "{err}");
    let (code, _, err) = run(bin()
        .args(["fmt", "--check"])
        .arg(root().join("tests/passes")));
    assert_eq!(code, 0, "run `isoline fmt tests/passes`: {err}");
}

/// Image inputs (#70): a graph next to its texture builds; the stamp holds
/// the image's content hash, so changing only the image rebuilds; a
/// missing image is a diagnostic on its path (exit 1).
#[test]
fn image_inputs_build_and_rebuild_when_the_file_changes() {
    let dir = scratch("image");
    std::fs::copy(root().join("tests/images/tile.png"), dir.join("rock.png")).unwrap();
    let graph = dir.join("g.isoline");
    std::fs::write(&graph, "out albedo = image(\"rock.png\")\n").unwrap();
    let out = dir.join("out");
    let build = || {
        run(bin()
            .arg("build")
            .arg(&graph)
            .args(["--size", "16", "--backend", "cpu", "--out"])
            .arg(&out))
    };
    let (code, _, err) = build();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("1 image"), "{err}");
    let first = std::fs::read(out.join("g_albedo.png")).unwrap();
    let (code, _, err) = build();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("fresh"), "{err}");
    // A different image under the same name: not fresh, a new result.
    std::fs::copy(
        root().join("tests/golden/rings_albedo.png"),
        dir.join("rock.png"),
    )
    .unwrap();
    let (code, _, err) = build();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("baked") && !err.contains("fresh"), "{err}");
    assert_ne!(std::fs::read(out.join("g_albedo.png")).unwrap(), first);
    // Gone: an error on the string.
    std::fs::remove_file(dir.join("rock.png")).unwrap();
    let (code, _, err) = build();
    assert_eq!(code, 1, "{err}");
    assert!(
        err.contains("E0227") && err.contains("cannot read image `rock.png`"),
        "{err}"
    );
    assert!(err.contains("no such file"), "{err}");
}

/// #100: `--only` bakes any top-level `let`, param or block output, named
/// like an output; a second run is fresh; an unknown name lists the valid
/// ones; a value that reads a pass bakes too (#79).
#[test]
fn build_only_bakes_lets_params_and_block_outputs() {
    let out = scratch("only-values");
    let build = |only: &str| {
        run(bin()
            .arg("build")
            .arg(root().join("examples/bricks_blocks.isoline"))
            .args(["--size", "16", "--backend", "cpu", "--only", only])
            .args(["--message-format", "json", "--out"])
            .arg(&out))
    };
    let (code, stdout, err) = build("mask.m,shape,gap,albedo");
    assert_eq!(code, 0, "{err}");
    for f in ["mask.m", "shape", "gap", "albedo"] {
        assert!(
            out.join(format!("bricks_blocks_{f}.png")).is_file(),
            "missing {f}"
        );
    }
    assert!(!out.join("bricks_blocks_height.png").exists());
    let artifacts = |s: &str| s.lines().filter(|l| l.contains("\"artifact\"")).count();
    assert_eq!(artifacts(&stdout), 4, "{stdout}");
    let (code, stdout, err) = build("mask.m,shape,gap,albedo");
    assert_eq!(code, 0, "{err}");
    assert!(stdout.contains("\"fresh_graphs\":1"), "{stdout}");
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(root().join("examples/bricks_blocks.isoline"))
        .args(["--size", "16", "--only", "mask.x", "--out"])
        .arg(&out));
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("outputs: height, normal, albedo, orm; lets: height; params: rows, cols, gap; block outputs: shape.s, mask.m"),
        "{err}"
    );
    let graph = out.join("pass.isoline");
    std::fs::write(
        &graph,
        "pass h = fbm(uv, freq=4)\nlet b = h * 0.5\nout o = b\n",
    )
    .unwrap();
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&graph)
        .args(["--size", "16", "--backend", "cpu", "--only", "b", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    assert!(out.join("pass_b.png").is_file());
}

/// A baked `let` is the same pixels as an `out` of the same value.
#[test]
fn baked_let_matches_an_out_of_it() {
    let out = scratch("only-let-eq");
    let graph = out.join("g.isoline");
    std::fs::write(
        &graph,
        "let n = fbm(uv, freq=4)\nout a = n\nout b = n * 2.0\n",
    )
    .unwrap();
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&graph)
        .args(["--size", "16", "--backend", "cpu", "--only", "n,a", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read(out.join("g_n.png")).unwrap(),
        std::fs::read(out.join("g_a.png")).unwrap()
    );
}

/// #100: `isoline nodes FILE [NAME]` lists a graph's blocks and fns, with
/// signatures (block types inferred where not written) and `#[doc]`.
#[test]
fn nodes_for_a_file() {
    let blocks = root().join("examples/bricks_blocks.isoline");
    let rings = root().join("examples/rings.isoline");
    let (code, out, err) = run(bin().arg("nodes").arg(&blocks));
    assert_eq!(code, 0, "{err}");
    assert!(
        out.contains("block shape(rows: int = rows, cols: int = cols, gap: float = gap) -> s: sdf"),
        "{out}"
    );
    assert!(out.contains("Chipped brick distance field"), "{out}");
    assert!(
        out.contains("block mask(d: sdf = shape, soft: float = 0.004) -> m: float"),
        "{out}"
    );
    let (code, out, err) = run(bin().arg("nodes").arg(&rings).arg("ring"));
    assert_eq!(code, 0, "{err}");
    assert!(
        out.starts_with("fn ring(p: vec2, r: float, w: float = 0.04) -> sdf\n"),
        "{out}"
    );
    assert!(out.contains("rings.isoline:9"), "{out}");
    let (code, out, err) = run(bin().arg("nodes").arg(&blocks).arg("--json"));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let nodes = v["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["kind"], "block");
    assert_eq!(nodes[0]["doc"], "Chipped brick distance field");
    assert_eq!(nodes[1]["inputs"][0]["binding"], "shape");
    assert_eq!(nodes[1]["outputs"][0]["type"], "float");
    let (code, out, _) = run(bin().arg("nodes").arg(&rings).args(["cell", "--json"]));
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v[0]["returns"], "vec2");
    assert_eq!(v[0]["params"][1]["type"], "int");
    let (code, _, err) = run(bin().arg("nodes").arg(&rings).arg("rng"));
    assert_eq!(code, 2);
    assert!(err.contains("did you mean `ring`?"), "{err}");
    let (code, _, _) = run(bin().args(["nodes", "missing.isoline"]));
    assert_eq!(code, 3);
    let (code, _, _) = run(bin().args(["nodes", "fbm", "octaves"]));
    assert_eq!(code, 2, "a NAME needs a file first");
    let (code, out, _) = run(bin().args(["nodes", "fbm", "--json"]));
    assert_eq!(code, 0);
    assert!(out.contains("\"category\":\"noise\""), "{out}");
}

/// #100: `--tile NxM` also writes `NAME.tiled.png` (always PNG), the
/// output repeated; a value baked with `--only` gets one too.
#[test]
fn build_tile_writes_contact_sheets() {
    let out = scratch("tile");
    let build = || {
        run(bin()
            .arg("build")
            .arg(root().join("examples/bricks_blocks.isoline"))
            .args(["--size", "16x8", "--backend", "cpu", "--format", "exr"])
            .args(["--only", "albedo,mask.m", "--tile", "3x2", "--out"])
            .arg(&out))
    };
    let (code, _, err) = build();
    assert_eq!(code, 0, "{err}");
    for name in ["albedo", "mask.m"] {
        assert!(out.join(format!("bricks_blocks_{name}.exr")).is_file());
        let png = std::fs::read(out.join(format!("bricks_blocks_{name}.tiled.png"))).unwrap();
        // IHDR: width and height, big-endian, after the 8-byte signature
        // and the chunk's length and type.
        let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!((dim(16), dim(20)), (48, 16), "{name}");
    }
    let (code, _, err) = build();
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("up to date (4 file(s)"), "{err}");
    std::fs::remove_file(out.join("bricks_blocks_albedo.tiled.png")).unwrap();
    let (_, _, err) = build();
    assert!(err.contains("wrote"), "a missing sheet rebakes: {err}");
    let (code, _, _) = run(bin().args(["build", "--tile", "17"]));
    assert_eq!(code, 2);
}

/// #100: `let:NAME` / `out:NAME` / `param:NAME` pick the kind when names
/// clash; a plain name keeps preferring the `out`. `--only` errors are JSON
/// diagnostics (code, name, valid names) in JSON mode, and exit 2.
#[test]
fn build_only_prefixes_and_json_errors() {
    let out = scratch("only-prefix");
    let graph = root().join("examples/bricks_blocks.isoline");
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&graph)
        .args(["--size", "16", "--backend", "cpu"])
        .args(["--only", "height,let:height,out:height,param:gap", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    let names: Vec<String> = {
        let mut v: Vec<String> = std::fs::read_dir(&out)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    assert_eq!(
        names,
        [
            "bricks_blocks_height.png",
            "bricks_blocks_let-height.png",
            "bricks_blocks_param-gap.png"
        ]
    );
    // Where the out and the let differ, each prefix bakes its own.
    let clash = out.join("clash.isoline");
    std::fs::write(
        &clash,
        "let v = fbm(uv, freq=4)
out v = 1.0 - v
",
    )
    .unwrap();
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&clash)
        .args(["--size", "16", "--backend", "cpu"])
        .args(["--only", "v,let:v", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    assert_ne!(
        std::fs::read(out.join("clash_v.png")).unwrap(),
        std::fs::read(out.join("clash_let-v.png")).unwrap(),
    );
    let json_err = |g: &Path, only: &str| {
        let (code, stdout, _) = run(bin()
            .arg("build")
            .arg(g)
            .args(["--size", "16", "--backend", "cpu", "--only", only])
            .args(["--message-format", "json", "--out"])
            .arg(&out));
        assert_eq!(code, 2, "{stdout}");
        let d: serde_json::Value = stdout
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["type"] == "diagnostic")
            .unwrap_or_else(|| panic!("no diagnostic: {stdout}"));
        assert_eq!(d["severity"], "error");
        d
    };
    for only in ["nope", "let:normal", "out:shape"] {
        let d = json_err(&graph, only);
        assert_eq!(d["code"], "E0901");
        assert_eq!(d["name"], only);
        assert_eq!(d["valid_names"]["lets"], serde_json::json!(["height"]));
        assert_eq!(
            d["valid_names"]["block_outputs"],
            serde_json::json!(["shape.s", "mask.m"])
        );
    }
    let pass = out.join("pass.isoline");
    std::fs::write(
        &pass,
        "pass h = fbm(uv, freq=4)\nlet b = h * 0.5\nout o = b\n",
    )
    .unwrap();
    // A value that reads a pass bakes on its own, through its stages, as
    // the out of the same value does (#79; E0902 until then).
    let (code, _, err) = run(bin()
        .arg("build")
        .arg(&pass)
        .args(["--size", "16", "--backend", "cpu", "--only", "o,b", "--out"])
        .arg(&out));
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        std::fs::read(out.join("pass_o.png")).unwrap(),
        std::fs::read(out.join("pass_b.png")).unwrap(),
    );
}
