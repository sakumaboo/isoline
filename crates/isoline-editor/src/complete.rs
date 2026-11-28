//! INSERT-mode autocompletion and signature hints (#57, docs/guides/editor.md),
//! for the code pane and the node editor: the popup, its keys and
//! the signature hint, drawn with egui.
//!
//! What may be completed where, the candidates, their ranking, the text an
//! accepted entry writes, the signature hint and the help tooltip are pure
//! and live in [`isoline_edit::complete`] (shared with `isoline lsp`, #102);
//! they are re-exported here.

pub use isoline_edit::complete::*;

use isoline_lang::Compiled;
use isoline_lang::ast::File;

/// What this frame's input did to the field, for [`next_open`]: `events`
/// are the frame's input after the popup took its keys; `changed` whether
/// the field's text changed, `shrank` whether it got shorter, `moved`
/// whether the cursor moved.
pub fn typed(events: &[egui::Event], changed: bool, shrank: bool, moved: bool) -> Typed {
    if !changed {
        return if moved { Typed::Moved } else { Typed::Nothing };
    }
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            egui::Event::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    if events.iter().any(|e| matches!(e, egui::Event::Paste(_))) {
        return Typed::Other(' ');
    }
    match text.chars().last() {
        Some(_) if text.chars().all(is_ident) => Typed::Ident,
        Some(c) => Typed::Other(c),
        None if shrank => Typed::Deleted,
        // Enter or Tab: a newline or an indent.
        None => Typed::Other('\n'),
    }
}

/// The field's event filter (#57): it keeps Tab and the arrows, and, while
/// the popup is open, Esc, which then closes the popup instead of taking
/// the keyboard away (INSERT stays).
pub fn filter(open: bool) -> egui::EventFilter {
    egui::EventFilter {
        tab: true,
        horizontal_arrows: true,
        vertical_arrows: true,
        escape: open,
    }
}

/// The rows the list shows before it scrolls.
const ROWS: usize = 10;

/// The popup between frames. Its state is not part of the undo history.
#[derive(Default)]
pub struct Popup {
    /// The text field it belongs to; another one taking the keyboard
    /// closes it.
    owner: Option<egui::Id>,
    open: bool,
    /// Opened with Ctrl+Space: deleting the whole word keeps it open.
    explicit: bool,
    /// Ctrl+Space was pressed: open at the next look.
    request: bool,
    selected: usize,
    /// The prefix the selection belongs to; a new one selects the best
    /// match again.
    word: String,
    /// The selection moved by key: scroll it into view.
    scroll: bool,
    /// The text, cursor, site and matches last looked at.
    cache: Option<(String, usize, Site, Vec<Cand>)>,
}

impl Popup {
    /// Whether it is open on the field `id`.
    pub fn is_open(&self, id: egui::Id) -> bool {
        self.open && self.owner == Some(id)
    }

    pub fn close(&mut self) {
        self.open = false;
        self.explicit = false;
        self.request = false;
    }

    /// Follow the field that has the keyboard: another one closes it.
    fn own(&mut self, id: egui::Id) {
        if self.owner != Some(id) {
            self.close();
            self.owner = Some(id);
        }
    }

    /// The site at byte `at` of `text` (the file) and its matches, best
    /// first. `compiled` is the last compile, for types.
    pub fn look(&mut self, text: &str, at: usize, compiled: &Compiled) -> (Site, Vec<Cand>) {
        if let Some((t, a, s, l)) = &self.cache
            && *a == at
            && t == text
        {
            return (s.clone(), l.clone());
        }
        let s = site(text, at);
        let list = if s.ctx == Ctx::None {
            Vec::new()
        } else {
            let file = isoline_lang::parser::parse(text).file;
            rank(candidates(&s, text, &file, compiled), s.prefix(text))
        };
        self.cache = Some((text.to_string(), at, s.clone(), list.clone()));
        (s, list)
    }

    /// The popup's keys, before the field `id` sees them: Ctrl+Space asks
    /// to open it; while it is open ↑ / ↓ move, Esc closes it (INSERT
    /// stays), and Tab or Enter accept the selected entry, returned as the
    /// edit to make with the entry's name. Accepting what is already
    /// written only closes the list, and Enter then types its newline.
    pub fn keys(
        &mut self,
        ctx: &egui::Context,
        id: egui::Id,
        text: &str,
        at: usize,
        compiled: &Compiled,
    ) -> Option<(Insert, String)> {
        use egui::{Key, Modifiers};
        self.own(id);
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Space)) {
            self.request = true;
        }
        if !self.open {
            return None;
        }
        let (site, list) = self.look(text, at, compiled);
        let (down, up, esc) = ctx.input_mut(|i| {
            (
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Escape),
            )
        });
        if esc {
            self.close();
            return None;
        }
        if down + up > 0 {
            let last = list.len().saturating_sub(1);
            self.selected = (self.selected + down).saturating_sub(up).min(last);
            self.scroll = true;
        }
        let (tab, enter) = ctx.input(|i| {
            let plain = |k| {
                i.events.iter().any(|e| {
                    matches!(e, egui::Event::Key { key, pressed: true, modifiers, .. }
                        if *key == k && modifiers.is_none())
                })
            };
            (plain(Key::Tab), plain(Key::Enter))
        });
        if !(tab || enter) {
            return None;
        }
        let c = list.get(self.selected)?;
        let ins = insert(c, &site);
        let noop = ins.is_noop(text);
        self.close();
        if noop && enter {
            return None;
        }
        ctx.input_mut(|i| {
            i.consume_key(Modifiers::NONE, if tab { Key::Tab } else { Key::Enter });
        });
        (!noop).then(|| (ins, c.name.clone()))
    }

    /// After the field `id` ran: open or close the list for what was typed
    /// (see [`next_open`]) at byte `at` of `text`. Returns the site and the
    /// list to show (empty when closed).
    pub fn after(
        &mut self,
        id: egui::Id,
        typed: Typed,
        text: &str,
        at: usize,
        compiled: &Compiled,
    ) -> (Site, Vec<Cand>) {
        self.own(id);
        let (site, list) = self.look(text, at, compiled);
        let request = std::mem::take(&mut self.request);
        self.open = if request {
            self.explicit = true;
            site.ctx != Ctx::None && !list.is_empty()
        } else {
            next_open(self.open, self.explicit, typed, &site, &list)
        };
        if !self.open {
            self.explicit = false;
            return (site, Vec::new());
        }
        let word = site.prefix(text).to_string();
        if word != self.word {
            self.word = word;
            self.selected = 0;
        }
        self.selected = self.selected.min(list.len().saturating_sub(1));
        (site, list)
    }

    /// Draw the list under the caret (`caret`, screen), or above it when
    /// there is no room below, with the selected entry's help tooltip
    /// (`tip`) beside it. Returns whether the list went above.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        caret: egui::Rect,
        list: &[Cand],
        tip: impl Fn(&Cand) -> Option<String>,
    ) -> bool {
        use crate::theme::{ACCENT, BORDER, DIM, PANEL, TEXT, mono};
        use egui::text::{LayoutJob, TextFormat};
        if list.is_empty() {
            return false;
        }
        let row = ctx.fonts_mut(|f| f.row_height(&mono()));
        let height = row * list.len().min(ROWS) as f32 + 12.0;
        let above = caret.bottom() + height > ctx.content_rect().bottom()
            && caret.top() - height > ctx.content_rect().top();
        // Placed by its top-left corner, so the list gets its full height
        // either way.
        let pos = if above {
            caret.left_top() - egui::vec2(0.0, height + 2.0)
        } else {
            caret.left_bottom() + egui::vec2(0.0, 2.0)
        };
        let fmt = |c| TextFormat::simple(mono(), c);
        let w = list
            .iter()
            .map(|c| c.name.chars().count())
            .max()
            .unwrap_or(0)
            .clamp(8, 28);
        let tw = list
            .iter()
            .map(|c| c.ty.chars().count())
            .max()
            .unwrap_or(0)
            .min(14);
        let scroll = std::mem::take(&mut self.scroll);
        let selected = self.selected;
        let area = egui::Area::new(egui::Id::unique("isoline-complete-list"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .inner_margin(crate::theme::margin(crate::theme::GAP_S))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(row * ROWS as f32 + 4.0)
                            .min_scrolled_height(row * list.len().min(ROWS) as f32)
                            .auto_shrink([true, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for (k, c) in list.iter().enumerate() {
                                    let sel = k == selected;
                                    let mut job = LayoutJob::default();
                                    let name: String = c.name.chars().take(w).collect();
                                    let mark = if sel { "▸" } else { " " };
                                    job.append(
                                        &format!("{mark}{name:<w$} "),
                                        0.0,
                                        fmt(if sel { ACCENT } else { TEXT }),
                                    );
                                    let ty: String = c.ty.chars().take(tw).collect();
                                    job.append(
                                        &format!("{:<9}{ty:<tw$}", c.kind.label()),
                                        0.0,
                                        fmt(DIM),
                                    );
                                    let slot = crate::theme::row_slot(ui);
                                    let r = ui.add(
                                        egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend),
                                    );
                                    // Rows are padded to one width (#163).
                                    if sel {
                                        crate::theme::highlight_row(ui, slot, r.rect, false);
                                    }
                                    if sel && scroll {
                                        r.scroll_to_me(None);
                                    }
                                }
                            });
                    });
            });
        let Some(text) = list.get(selected).and_then(&tip) else {
            return above;
        };
        // Beside the list: on its right, or on its left near the screen's
        // right edge.
        let r = area.response.rect;
        let room = ctx.content_rect().right() - r.right();
        // Level with the list's edge nearest the caret.
        let (right, left) = if above {
            (r.right_bottom(), r.left_bottom())
        } else {
            (r.right_top(), r.left_top())
        };
        let v = if above {
            egui::Align::BOTTOM
        } else {
            egui::Align::TOP
        };
        let (pos, pivot) = if room > 380.0 {
            (
                right + egui::vec2(4.0, 0.0),
                egui::Align2([egui::Align::LEFT, v]),
            )
        } else {
            (
                left - egui::vec2(4.0, 0.0),
                egui::Align2([egui::Align::RIGHT, v]),
            )
        };
        egui::Area::new(egui::Id::unique("isoline-complete-tip"))
            .order(egui::Order::Tooltip)
            .fixed_pos(pos)
            .pivot(pivot)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::NONE
                    .fill(PANEL)
                    .stroke(egui::Stroke::new(1.0, BORDER))
                    .inner_margin(crate::theme::margin(crate::theme::PAD_POPUP))
                    .show(ui, |ui| {
                        ui.set_max_width(420.0);
                        ui.label(egui::RichText::new(text).font(mono()).color(TEXT));
                    });
            });
        above
    }
}

/// Draw the signature hint of `call` just above the caret (`below`: under
/// it, when the list took the room above): each overload on a line, the
/// current parameter in the accent colour, underlined (the monospace font
/// has no bold face).
pub fn show_hint(
    ctx: &egui::Context,
    caret: egui::Rect,
    call: &Call,
    below: bool,
    (file, src): (&File, &str),
) {
    use crate::theme::{ACCENT, BORDER, PANEL, TEXT, mono};
    use egui::text::{LayoutJob, TextFormat};
    let lines = hint(call, file, src);
    if lines.is_empty() {
        return;
    }
    let mut job = LayoutJob::default();
    for (k, line) in lines.iter().enumerate() {
        if k > 0 {
            job.append("\n", 0.0, TextFormat::simple(mono(), TEXT));
        }
        for (seg, current) in line {
            let mut f = TextFormat::simple(mono(), if *current { ACCENT } else { TEXT });
            if *current {
                f.underline = egui::Stroke::new(1.0, ACCENT);
            }
            job.append(seg, 0.0, f);
        }
    }
    egui::Area::new(egui::Id::unique("isoline-complete-hint"))
        .order(egui::Order::Tooltip)
        .fixed_pos(if below {
            caret.left_bottom() + egui::vec2(0.0, 2.0)
        } else {
            caret.left_top() - egui::vec2(0.0, 2.0)
        })
        .pivot(if below {
            egui::Align2::LEFT_TOP
        } else {
            egui::Align2::LEFT_BOTTOM
        })
        .interactable(false)
        .show(ctx, |ui| {
            egui::Frame::NONE
                .fill(PANEL)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .inner_margin(crate::theme::margin(crate::theme::GAP_S))
                .show(ui, |ui| {
                    ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_frame_typed() {
        use egui::Event;
        let t = |s: &str| Event::Text(s.into());
        assert_eq!(typed(&[t("fb")], true, false, true), Typed::Ident);
        assert_eq!(
            typed(&[t("f"), t("(")], true, false, true),
            Typed::Other('(')
        );
        assert_eq!(typed(&[], true, true, true), Typed::Deleted);
        assert_eq!(typed(&[], true, false, true), Typed::Other('\n'));
        let paste = [Event::Paste("fbm".into())];
        assert_eq!(typed(&paste, true, false, true), Typed::Other(' '));
        assert_eq!(typed(&[], false, false, true), Typed::Moved);
        assert_eq!(typed(&[], false, false, false), Typed::Nothing);
    }
}
