//! Pane sizes (#48): the canvas / right column split, the code pane under
//! the canvas, and the preview, params and diagnostics stacked on the
//! right. Each border can be dragged; the sizes are fractions of the space
//! they split, so they survive a window resize, and are saved across runs
//! through eframe's storage ([`Layout::encode`]).

use egui::{Pos2, Rect, pos2};

/// The smallest a pane gets, in points.
pub const MIN_W: f32 = 200.0;
pub const MIN_H: f32 = 60.0;
/// How far either side of a border the pointer grabs it.
pub const GRAB: f32 = 3.0;

/// A draggable border.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Border {
    /// Between the canvas (and code pane) and the right column.
    Split,
    /// Between the canvas and the code pane.
    Code,
    /// Between preview and params.
    Preview,
    /// Between params and diagnostics.
    Params,
}

impl Border {
    pub const ALL: [Border; 4] = [Border::Split, Border::Code, Border::Preview, Border::Params];

    /// Whether it is a vertical line, dragged sideways.
    pub fn vertical(self) -> bool {
        self == Border::Split
    }
}

/// The pane sizes. `None` sizes follow the content (the default).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The canvas column's share of the width.
    pub split: f32,
    /// The code pane's share of the canvas column's height.
    pub code: f32,
    /// The preview's share of the right column's height.
    pub preview: Option<f32>,
    /// The params pane's share of the right column's height.
    pub params: Option<f32>,
}

impl Default for Layout {
    fn default() -> Layout {
        Layout {
            split: 0.62,
            code: 0.42,
            preview: None,
            params: None,
        }
    }
}

/// Where everything goes this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rects {
    pub graph: Rect,
    /// Zero height while the code pane is closed.
    pub code: Rect,
    pub preview: Rect,
    pub params: Rect,
    pub diag: Rect,
}

impl Rects {
    /// The canvas column (canvas and code pane).
    pub fn left(&self) -> Rect {
        self.graph.union(self.code)
    }

    /// The right column.
    pub fn right(&self) -> Rect {
        self.preview.union(self.diag)
    }

    /// The border's line as a thin rect, or `None` when it isn't shown.
    pub fn line(&self, b: Border) -> Option<Rect> {
        let r = match b {
            Border::Split => {
                let x = self.graph.right();
                Rect::from_x_y_ranges(x..=x, self.graph.top()..=self.code.bottom())
            }
            Border::Code if self.code.height() > 0.0 => {
                let y = self.code.top();
                Rect::from_x_y_ranges(self.code.x_range(), y..=y)
            }
            Border::Code => return None,
            Border::Preview => {
                let y = self.preview.bottom();
                Rect::from_x_y_ranges(self.preview.x_range(), y..=y)
            }
            Border::Params => {
                let y = self.params.bottom();
                Rect::from_x_y_ranges(self.params.x_range(), y..=y)
            }
        };
        Some(r)
    }

    /// The area that grabs the border.
    pub fn handle(&self, b: Border) -> Option<Rect> {
        self.line(b).map(|r| r.expand(GRAB))
    }
}

/// `v` within `lo..=hi`, or `lo` when the range is empty.
fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.min(hi).max(lo)
}

impl Layout {
    /// Lay out `body`. `auto_preview` and `auto_params` are the heights the
    /// preview and params panes take while their size is unset.
    pub fn rects(&self, body: Rect, code_open: bool, auto_preview: f32, auto_params: f32) -> Rects {
        let w = body.width();
        let split_x = (body.left() + clamp(w * self.split, MIN_W, w - MIN_W)).round();
        let left = body.with_max_x(split_x);
        let right = body.with_min_x(split_x);
        let code_h = if code_open {
            clamp(left.height() * self.code, MIN_H, left.height() - MIN_H).round()
        } else {
            0.0
        };
        let graph = left.with_max_y(left.bottom() - code_h);
        let code = left.with_min_y(graph.bottom());
        let h = right.height();
        let preview_h = self.preview.map_or(auto_preview, |f| f * h);
        let preview_h = clamp(preview_h, MIN_H, h - 2.0 * MIN_H).round();
        let params_h = self.params.map_or(auto_params, |f| f * h);
        let params_h = clamp(params_h, MIN_H, h - preview_h - MIN_H).round();
        let preview = right.with_max_y(right.top() + preview_h);
        let params = Rect::from_min_max(
            pos2(right.left(), preview.bottom()),
            pos2(right.right(), preview.bottom() + params_h),
        );
        let diag = right.with_min_y(params.bottom());
        Rects {
            graph,
            code,
            preview,
            params,
            diag,
        }
    }

    /// Move border `b` to the pointer at `p`, given this frame's `r`. The
    /// next [`Layout::rects`] clamps it to the minimum pane sizes.
    pub fn drag(&mut self, b: Border, p: Pos2, r: &Rects) {
        let (left, right) = (r.left(), r.right());
        let share = |v: f32, len: f32| if len > 0.0 { v / len } else { 0.0 };
        match b {
            Border::Split => {
                let body = left.union(right);
                self.split = share(p.x - body.left(), body.width()).clamp(0.0, 1.0);
            }
            Border::Code => {
                self.code = share(left.bottom() - p.y, left.height()).clamp(0.0, 1.0);
            }
            Border::Preview => {
                let h = right.height();
                // Keep params where it is on screen.
                let params_bottom = r.params.bottom();
                let y = p.y.min(params_bottom - MIN_H);
                self.preview = Some(share(y - right.top(), h).clamp(0.0, 1.0));
                self.params = Some(share(params_bottom - y.max(right.top()), h).clamp(0.0, 1.0));
            }
            Border::Params => {
                self.params = Some(share(p.y - r.preview.bottom(), right.height()).clamp(0.0, 1.0));
            }
        }
    }

    /// Put border `b` back to its default.
    pub fn reset(&mut self, b: Border) {
        let d = Layout::default();
        match b {
            Border::Split => self.split = d.split,
            Border::Code => self.code = d.code,
            Border::Preview => self.preview = d.preview,
            Border::Params => self.params = d.params,
        }
    }

    /// `split=0.62 code=0.42 preview=- params=0.2`, for eframe's storage.
    pub fn encode(&self) -> String {
        let opt = |v: Option<f32>| v.map_or("-".to_string(), |v| format!("{v:.4}"));
        format!(
            "split={:.4} code={:.4} preview={} params={}",
            self.split,
            self.code,
            opt(self.preview),
            opt(self.params)
        )
    }

    /// Read [`Layout::encode`]'s text; anything missing or unreadable keeps
    /// its default.
    pub fn decode(s: &str) -> Layout {
        let mut l = Layout::default();
        let frac = |v: &str| v.parse::<f32>().ok().filter(|f| (0.0..=1.0).contains(f));
        for (k, v) in s.split_whitespace().filter_map(|kv| kv.split_once('=')) {
            match k {
                "split" => l.split = frac(v).unwrap_or(l.split),
                "code" => l.code = frac(v).unwrap_or(l.code),
                "preview" => l.preview = frac(v),
                "params" => l.params = frac(v),
                _ => {}
            }
        }
        l
    }
}

/// The storage key the layout is saved under.
pub const STORAGE_KEY: &str = "isoline-panes";

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn body() -> Rect {
        Rect::from_min_size(pos2(0.0, 20.0), vec2(1400.0, 860.0))
    }

    fn assert_tiles(r: &Rects, body: Rect) {
        assert_eq!(r.left().union(r.right()), body);
        assert_eq!(r.graph.right(), r.right().left());
        assert_eq!(r.graph.bottom(), r.code.top());
        assert_eq!(r.preview.bottom(), r.params.top());
        assert_eq!(r.params.bottom(), r.diag.top());
        assert_eq!(r.diag.bottom(), body.bottom());
        for p in [r.graph, r.preview, r.params, r.diag] {
            assert!(p.height() >= MIN_H - 0.5 && p.width() >= MIN_W, "{p:?}");
        }
    }

    #[test]
    fn default_layout_matches_the_old_fixed_one() {
        let r = Layout::default().rects(body(), true, 500.0, 100.0);
        assert_tiles(&r, body());
        assert_eq!(r.graph.right(), (1400.0f32 * 0.62).round());
        assert_eq!(r.code.height(), (860.0f32 * 0.42).round());
        assert_eq!(r.preview.height(), 500.0);
        assert_eq!(r.params.height(), 100.0);
        let closed = Layout::default().rects(body(), false, 500.0, 100.0);
        assert_eq!(closed.code.height(), 0.0);
        assert_eq!(closed.line(Border::Code), None);
    }

    #[test]
    fn dragging_moves_each_border_to_the_pointer() {
        let b = body();
        let mut l = Layout::default();
        let r = l.rects(b, true, 500.0, 100.0);
        l.drag(Border::Split, pos2(700.0, 300.0), &r);
        let r = l.rects(b, true, 500.0, 100.0);
        assert_eq!(r.graph.right(), 700.0);
        l.drag(Border::Code, pos2(100.0, 600.0), &r);
        let r = l.rects(b, true, 500.0, 100.0);
        assert_eq!(r.code.top(), 600.0);
        l.drag(Border::Params, pos2(900.0, 700.0), &r);
        let r = l.rects(b, true, 500.0, 100.0);
        assert_eq!(r.params.bottom(), 700.0);
        // Moving the preview border leaves the params / diagnostics one.
        l.drag(Border::Preview, pos2(900.0, 300.0), &r);
        let r = l.rects(b, true, 500.0, 100.0);
        assert_eq!(r.preview.bottom(), 300.0);
        assert_eq!(r.params.bottom(), 700.0);
        assert_tiles(&r, b);
    }

    #[test]
    fn panes_keep_a_minimum_size() {
        let b = body();
        let mut l = Layout::default();
        let r = l.rects(b, true, 500.0, 100.0);
        l.drag(Border::Split, pos2(-50.0, 0.0), &r);
        l.drag(Border::Code, pos2(0.0, 0.0), &r);
        l.drag(Border::Params, pos2(0.0, 2000.0), &r);
        let r = l.rects(b, true, 500.0, 100.0);
        assert_tiles(&r, b);
        assert_eq!(r.graph.width(), MIN_W);
        assert_eq!(r.graph.height(), MIN_H);
        assert_eq!(r.diag.height(), MIN_H);
        l.drag(Border::Preview, pos2(0.0, 2000.0), &r);
        assert_tiles(&l.rects(b, true, 500.0, 100.0), b);
        // A small window still tiles.
        let small = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 400.0));
        let r = l.rects(small, true, 500.0, 300.0);
        assert_eq!(r.diag.bottom(), small.bottom());
        assert_eq!(r.left().union(r.right()), small);
    }

    #[test]
    fn reset_and_round_trip() {
        let mut l = Layout {
            split: 0.5,
            code: 0.3,
            preview: Some(0.55),
            params: None,
        };
        assert_eq!(Layout::decode(&l.encode()), l);
        l.params = Some(0.125);
        assert_eq!(Layout::decode(&l.encode()), l);
        l.reset(Border::Preview);
        assert_eq!(l.preview, None);
        l.reset(Border::Split);
        assert_eq!(l.split, Layout::default().split);
        // Unreadable or out-of-range values fall back to the defaults.
        assert_eq!(Layout::decode(""), Layout::default());
        assert_eq!(
            Layout::decode("split=7 code=x preview=-0.5 junk"),
            Layout::default()
        );
    }

    #[test]
    fn handles_sit_on_the_borders() {
        let r = Layout::default().rects(body(), true, 500.0, 100.0);
        for b in Border::ALL {
            let line = r.line(b).unwrap();
            let grab = r.handle(b).unwrap();
            assert_eq!(grab.size(), line.size() + vec2(2.0 * GRAB, 2.0 * GRAB));
            if b.vertical() {
                assert_eq!(line.width(), 0.0);
            } else {
                assert_eq!(line.height(), 0.0);
            }
        }
    }
}
