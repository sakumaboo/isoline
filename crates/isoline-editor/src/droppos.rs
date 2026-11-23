//! Where a file dropped from the OS fell (#119).
//!
//! winit 0.30 reports no position with a drop, and on Windows no cursor
//! moves reach egui during the OLE drag, so egui's pointer is stale or
//! missing when the files arrive. On Windows the real cursor is read at the
//! moment of the drop; elsewhere egui's pointer is the best there is.

use egui::{Pos2, pos2};

/// The drop point in egui points of the viewport `ctx` is drawing, if known.
pub fn drop_pos(ctx: &egui::Context) -> Option<Pos2> {
    let (inner, ppp, pointer) = ctx.input(|i| {
        (
            i.viewport().inner_rect,
            i.pixels_per_point,
            i.pointer.hover_pos().or(i.pointer.latest_pos()),
        )
    });
    os_cursor()
        .zip(inner)
        .map(|(px, inner)| to_points(px, inner.min, ppp))
        .or(pointer)
}

/// A cursor at `px` (physical screen pixels) in egui points of a viewport
/// whose inner rectangle starts at `inner_min` (screen points, as egui-winit
/// reports it: physical pixels over `ppp`).
pub fn to_points(px: (i32, i32), inner_min: Pos2, ppp: f32) -> Pos2 {
    pos2(
        px.0 as f32 / ppp - inner_min.x,
        px.1 as f32 / ppp - inner_min.y,
    )
}

/// The cursor in physical screen pixels (the process is per-monitor DPI
/// aware through winit, so these are not virtualised).
#[cfg(windows)]
#[allow(unsafe_code)]
fn os_cursor() -> Option<(i32, i32)> {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: `p` is a valid, writable POINT for the whole call.
    let ok = unsafe { GetCursorPos(&mut p) };
    (ok != 0).then_some((p.x, p.y))
}

#[cfg(not(windows))]
fn os_cursor() -> Option<(i32, i32)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_pixels_to_viewport_points() {
        // 100% scale: the window's offset is taken off.
        assert_eq!(
            to_points((500, 300), pos2(100.0, 50.0), 1.0),
            pos2(400.0, 250.0)
        );
        // 150%: pixels become points before the (point) offset is removed.
        assert_eq!(
            to_points((900, 600), pos2(200.0, 100.0), 1.5),
            pos2(400.0, 300.0)
        );
        // A window on a monitor left of the primary one.
        assert_eq!(
            to_points((-1000, 40), pos2(-1200.0, 0.0), 1.0),
            pos2(200.0, 40.0)
        );
    }

    /// Dropped images land as a Ctrl+V paste does (#119): the group's
    /// top-left corner on the (snapped) drop point, keeping its spread.
    #[test]
    fn dropped_images_land_like_a_paste() {
        let src = "out o = 1.0\n";
        let file = isoline_lang::parser::parse(src).file;
        let files = [
            std::path::PathBuf::from("C:/g/rock.png"),
            std::path::PathBuf::from("C:/g/stone.png"),
        ];
        let (clip, _) = crate::pathops::image_clip(&file, &files, &["png"], Some("C:/g"));
        let at = (
            crate::placement::snap(413.0),
            crate::placement::snap(-187.0),
        );
        let p = crate::clip::paste(src, &clip, (at.0 as f32, at.1 as f32)).unwrap();
        let has = |s: &str| p.text.contains(s);
        assert!(
            has("#[pos(420, -180)]\nlet rock = image(\"rock.png\")"),
            "{}",
            p.text
        );
        assert!(
            has("#[pos(420, -20)]\nlet stone = image(\"stone.png\")"),
            "{}",
            p.text
        );
    }
}
