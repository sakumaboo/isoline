//! A generated stress graph for canvas performance (#41): about 200 nodes,
//! a mix of params, plain `let`s, blocks with literal widgets, colour
//! swatches and dashed (`uv` and param) wires, every node pinned by
//! `#[pos]`. Kept as a test fixture rather than in `examples/`.
//!
//! `ISOLINE_WRITE_STRESS=path cargo test -p isoline-editor stress` writes it
//! to `path`, for measuring the running editor with `ISOLINE_PROFILE=1`.

/// Nodes per group of [`stress_graph`].
#[allow(dead_code)]
pub const GROUP: usize = 10;

/// The stress graph's source: `groups` rows of [`GROUP`] nodes each, chained
/// row to row, plus two outputs.
pub fn stress_graph(groups: usize) -> String {
    let mut s = String::from("// generated stress graph (#41)\n");
    // Two columns of rows, so the whole graph is roughly as wide as tall.
    let at = |g: usize, j: usize| format!("#[pos({}, {})", (g % 2) * 2700 + j * 250, (g / 2) * 300);
    for g in 0..groups {
        let hue = |k: usize| {
            let v = (g * 37 + k * 91) % 256;
            format!("#{:02x}{:02x}{:02x}", v, (v * 3) % 256, 255 - v)
        };
        let preview = if g % 4 == 0 { ", preview" } else { "" };
        let prev_acc = if g == 0 {
            "0.0".to_string()
        } else {
            format!("acc_{}", g - 1)
        };
        let prev_col = if g == 0 {
            "#000000".to_string()
        } else {
            format!("col_{}", g - 1)
        };
        s += &format!(
            "{p0}]\nparam amp_{g} = 0.5 in 0.0..1.0\n\
             {p1}]\nparam soft_{g} = 0.2 in 0.0..1.0\n\
             {p2}]\nlet n_{g} = fbm(uv, freq={f}, octaves=3, seed={g})\n\
             {p3}]\nlet r_{g} = ridged(uv, freq={f2}, octaves=4, seed={g})\n\
             {p4}{preview}]\nblock shape_{g}(a: float = n_{g}, b: float = r_{g}, k: float = amp_{g}, s: float = 0.25) -> m: float {{\n    mix(a, b, k) + s\n}}\n\
             {p5}]\nblock mask_{g}(d: float = shape_{g}, soft: float = soft_{g}, lo: float = 0.1) -> m: float {{\n    d * soft + lo\n}}\n\
             {p6}]\nlet grad_{g} = gradient_map(mask_{g}, [0.0: {c0}, 0.5: {c1}, 1.0: {c2}])\n\
             {p7}]\nlet col_{g} = mix({prev_col}, grad_{g}, 0.5)\n\
             {p8}]\nlet h_{g} = mask_{g} * amp_{g}\n\
             {p9}]\nlet acc_{g} = {prev_acc} * 0.5 + h_{g} * 0.5\n\n",
            p0 = at(g, 0),
            p1 = at(g, 1),
            p2 = at(g, 2),
            p3 = at(g, 3),
            p4 = at(g, 4),
            p5 = at(g, 5),
            p6 = at(g, 6),
            p7 = at(g, 7),
            p8 = at(g, 8),
            p9 = at(g, 9),
            f = 2 + g % 6,
            f2 = 3 + g % 5,
            c0 = hue(0),
            c1 = hue(1),
            c2 = hue(2),
        );
    }
    let last = groups.saturating_sub(1);
    s += &format!(
        "{}]\nout height = acc_{last}\n{}]\nout albedo = col_{last}\n",
        at(groups, 0),
        at(groups, 1)
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stress_graph_compiles_cleanly_with_200_pinned_nodes() {
        let src = stress_graph(20);
        let c = crate::doc::compile_at(&src, 64);
        assert!(c.diagnostics.is_empty(), "{:?}", c.diagnostics);
        let g = crate::graph::build(&src, &c);
        // Not counting each reader's own `uv` node (#108).
        let n = g.nodes.iter().filter(|n| n.instance.is_none()).count();
        assert!((200..=210).contains(&n), "{n}");
        // Every statement's node is pinned (only the implicit `uv` is not).
        let pins = crate::canvas::pins(&c.file);
        assert_eq!(pins.len(), c.file.stmts.len());
        assert_eq!(
            g.nodes.iter().filter(|n| n.stmt.is_some()).count(),
            pins.len()
        );
        assert!(g.nodes.iter().any(|n| !n.swatches.is_empty()));
        assert!(g.edges.iter().any(|e| crate::graph::secondary(&g.nodes, e)));
        if let Ok(path) = std::env::var("ISOLINE_WRITE_STRESS") {
            std::fs::write(path, &src).expect("write the stress graph");
        }
    }

    /// Canvas frame time on the stress graph, headless: `Canvas::show` plus
    /// egui's tessellation, while panning with the pointer over empty
    /// canvas (so the wire hover test runs); then the app's text-change
    /// work: the colour palette scan, the graph build and the compile. Run with
    /// `cargo test --release -p isoline-editor canvas_frame_time -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn canvas_frame_time() {
        use egui::{Event, Pos2, RawInput, Rect, pos2, vec2};
        use std::time::{Duration, Instant};

        let stress = stress_graph(20);
        let bricks = include_str!("../../../examples/bricks_blocks.isoline");
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 860.0));
        for (name, src, zoom) in [
            ("stress", stress.as_str(), 0.25),
            ("stress", stress.as_str(), 0.62),
            ("stress", stress.as_str(), 1.0),
            ("bricks_blocks", bricks, 1.0),
        ] {
            let c = crate::doc::compile_at(src, 64);
            let g = crate::graph::build(src, &c);
            let subs: Vec<String> = g.nodes.iter().map(|n| n.op.clone()).collect();
            let mut canvas = crate::canvas::Canvas::default();
            canvas.sync(src, &c);
            let (mut show, mut tess) = (Duration::ZERO, Duration::ZERO);
            let mut vertices = 0;
            let frames = 300;
            for f in 0..frames + 5 {
                if f == 1 {
                    canvas.view = crate::canvas::View {
                        pan: vec2(-40.0, -30.0),
                        zoom,
                    };
                }
                // Mouse drags pan by whole pixels.
                canvas.view.pan += vec2((((f as f32) / 20.0).sin() * 6.0).round(), 1.0);
                let raw = RawInput {
                    screen_rect: Some(screen),
                    events: vec![Event::PointerMoved(pos2(560.0 + (f % 7) as f32, 20.0))],
                    ..RawInput::default()
                };
                let t = Instant::now();
                let out = ctx.run_ui(raw, |ui| {
                    let mut check = |_: usize, _: usize, _: usize, _: usize| Ok(());
                    let tip = |_: usize| None;
                    canvas.show(ui, screen, &g, &subs, None, &mut check, &tip);
                });
                let t2 = Instant::now();
                let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
                if f == 10 {
                    vertices = prims
                        .iter()
                        .map(|p| match &p.primitive {
                            egui::epaint::Primitive::Mesh(m) => m.vertices.len(),
                            egui::epaint::Primitive::Callback(_) => 0,
                        })
                        .sum();
                }
                std::hint::black_box(prims);
                if f >= 5 {
                    show += t2 - t;
                    tess += t2.elapsed();
                }
            }
            let ms = |d: Duration| d.as_secs_f64() * 1000.0 / frames as f64;
            println!(
                "{name} zoom {zoom:.2}: show {:.3} ms · tessellate {:.3} ms · total {:.3} ms per frame · {vertices} vertices",
                ms(show),
                ms(tess),
                ms(show + tess)
            );
        }
        let src = stress;
        let c = crate::doc::compile_at(&src, 64);
        let t = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(crate::colorpick::palette(&src));
        }
        println!(
            "colour palette scan: {:.3} ms",
            t.elapsed().as_secs_f64() * 10.0
        );
        let t = Instant::now();
        for _ in 0..100 {
            std::hint::black_box(crate::graph::build(&src, &c));
        }
        println!("graph build: {:.3} ms", t.elapsed().as_secs_f64() * 10.0);
        let t = Instant::now();
        for _ in 0..10 {
            std::hint::black_box(crate::thumbs::compile(
                &src,
                (512, 512),
                true,
                Default::default(),
            ));
        }
        println!("compile: {:.3} ms", t.elapsed().as_secs_f64() * 100.0);
    }
}
