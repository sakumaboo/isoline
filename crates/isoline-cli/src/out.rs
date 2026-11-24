//! Where command output goes: the process's stdout and stderr, or, inside
//! [`capture`], a buffer. `isoline mcp` runs the commands in-process and
//! turns what they print into tool results, so there is one code path.

use std::cell::RefCell;
use std::io::Write;

/// What a command printed inside [`capture`].
#[derive(Debug, Default, Clone)]
pub struct Captured {
    pub stdout: String,
    pub stderr: String,
}

thread_local! {
    static CAPTURE: RefCell<Option<Captured>> = const { RefCell::new(None) };
}

/// Run `f` with this thread's output collected instead of printed.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Captured) {
    let outer = CAPTURE.with(|c| c.replace(Some(Captured::default())));
    let r = f();
    let got = CAPTURE.with(|c| c.replace(outer)).unwrap_or_default();
    (r, got)
}

/// Whether this thread's output is being captured.
pub fn capturing() -> bool {
    CAPTURE.with(|c| c.borrow().is_some())
}

/// Write `s` to stdout (or the capture).
pub fn stdout(s: &str) {
    let done = CAPTURE.with(|c| match &mut *c.borrow_mut() {
        Some(cap) => {
            cap.stdout.push_str(s);
            true
        }
        None => false,
    });
    if !done {
        let _ = std::io::stdout().lock().write_all(s.as_bytes());
    }
}

/// Write `s` to stderr (or the capture).
pub fn stderr(s: &str) {
    let done = CAPTURE.with(|c| match &mut *c.borrow_mut() {
        Some(cap) => {
            cap.stderr.push_str(s);
            true
        }
        None => false,
    });
    if !done {
        let _ = std::io::stderr().lock().write_all(s.as_bytes());
    }
}
