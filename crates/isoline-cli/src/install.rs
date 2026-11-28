//! Reinstalling while isoline runs (#157).
//!
//! Windows does not let a running `.exe` be overwritten, so `cargo install`
//! fails with "Access is denied" while `isoline mcp`, `isoline lsp` or the
//! editor is running from the installed binary. It does let one be renamed:
//! `scripts/install.ps1`, `scripts/install.sh` and `isoline self-update` move
//! the installed binaries aside to `<name>.old-<unix seconds>` before they
//! run `cargo install`, and every isoline binary deletes those leftovers
//! when it starts ([`sweep_own`]); a delete fails while some process still
//! runs that copy, and is tried again next time.
//!
//! The long-running servers notice the new binary through a
//! [`BinaryWatch`]: the size and modification time of their executable,
//! taken at startup and compared on each request.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// What a binary moved aside gets after its name: `isoline.exe.old-1764000000`.
pub const OLD: &str = ".old-";

/// The installed binaries, by file name (`isoline.exe`, `isoline-editor.exe`).
pub fn binaries() -> [String; 2] {
    let s = std::env::consts::EXE_SUFFIX;
    [format!("isoline{s}"), format!("isoline-editor{s}")]
}

/// A left-over copy in a bin directory: `isoline.exe.old-…`.
fn is_old(name: &str) -> bool {
    binaries().iter().any(|b| {
        name.strip_prefix(b.as_str())
            .and_then(|r| r.strip_prefix(OLD))
            .is_some_and(|ts| !ts.is_empty())
    })
}

/// Delete the binaries moved aside in `dir`; the number deleted. Never
/// fails: a copy still running (Windows refuses the delete) or a directory
/// that cannot be read is left for next time.
pub fn sweep(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut n = 0;
    for e in entries.flatten() {
        let name = e.file_name();
        if name.to_str().is_some_and(is_old) && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    n
}

/// [`sweep`] the directory of the running binary. Called first thing by
/// `isoline` and `isoline-editor`; never fails and never prints.
pub fn sweep_own() {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        sweep(&dir);
    }
}

/// Where `cargo install` puts binaries: `$CARGO_INSTALL_ROOT/bin`, else
/// `$CARGO_HOME/bin`, else `~/.cargo/bin`. (A cargo config's
/// `install.root` is not read; set `CARGO_INSTALL_ROOT` instead.)
pub fn cargo_bin_dir() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    if let Some(r) = var("CARGO_INSTALL_ROOT") {
        return Some(PathBuf::from(r).join("bin"));
    }
    if let Some(h) = var("CARGO_HOME") {
        return Some(PathBuf::from(h).join("bin"));
    }
    var(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(|h| PathBuf::from(h).join(".cargo").join("bin"))
}

/// Move the installed binaries `names` in `dir` aside, so `cargo install` can write
/// new ones even while they run: `(from, to)` for each one moved. On an
/// error, the ones already moved are put back.
pub fn set_aside(dir: &Path, names: &[String]) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    let ts = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut moved = Vec::new();
    for b in names {
        let from = dir.join(b);
        if !from.is_file() {
            continue;
        }
        let mut to = dir.join(format!("{b}{OLD}{ts}"));
        let mut i = 1;
        while to.exists() {
            to = dir.join(format!("{b}{OLD}{ts}-{i}"));
            i += 1;
        }
        if let Err(e) = std::fs::rename(&from, &to) {
            restore(&moved);
            return Err(format!("could not move {} aside: {e}", from.display()));
        }
        moved.push((from, to));
    }
    Ok(moved)
}

/// Undo [`set_aside`] for each binary that was not replaced.
pub fn restore(moved: &[(PathBuf, PathBuf)]) {
    for (from, to) in moved {
        if !from.exists() {
            let _ = std::fs::rename(to, from);
        }
    }
}

/// The size and modification time of a file, `None` when it is missing.
type Stamp = Option<(u64, Option<SystemTime>)>;

fn stamp(path: &Path) -> Stamp {
    std::fs::metadata(path)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

/// Has the binary a server runs from been replaced since it started? Its
/// size and modification time, taken at startup, against the file now; the
/// answer stays yes once it is yes.
#[derive(Debug)]
pub struct BinaryWatch {
    path: PathBuf,
    at_start: Stamp,
    stale: AtomicBool,
    /// When the file was last looked at, so a burst of requests (an LSP
    /// client sends one per keystroke) costs one `stat`.
    checked: Mutex<Option<std::time::Instant>>,
}

/// The least time between two looks at the file.
const EVERY: std::time::Duration = std::time::Duration::from_millis(500);

impl BinaryWatch {
    /// Watch the file at `path`, as it is now.
    pub fn new(path: PathBuf) -> Self {
        BinaryWatch {
            at_start: stamp(&path),
            path,
            stale: AtomicBool::new(false),
            checked: Mutex::new(None),
        }
    }

    /// Watch the running binary; `None` when its path is unknown.
    pub fn current() -> Option<Self> {
        std::env::current_exe().ok().map(Self::new)
    }

    /// The binary on disk is no longer the one that started.
    pub fn stale(&self) -> bool {
        if self.stale.load(Ordering::Relaxed) {
            return true;
        }
        {
            let mut last = self.checked.lock().unwrap_or_else(|e| e.into_inner());
            let now = std::time::Instant::now();
            if last.is_some_and(|t| now.duration_since(t) < EVERY) {
                return false;
            }
            *last = Some(now);
        }
        let changed = self.at_start.is_some() && stamp(&self.path) != self.at_start;
        if changed {
            self.stale.store(true, Ordering::Relaxed);
        }
        changed
    }

    /// The file watched.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What to tell the user when [`stale`](Self::stale): `what` is the server
    /// (`MCP server`), `restart` how to restart it.
    pub fn notice(&self, what: &str, restart: &str) -> String {
        format!(
            "isoline was updated: {} is a new binary, but this {what} is still the old \
             one. {restart}",
            self.path.display()
        )
    }
}

/// `isoline self-update --from REPO`: move the installed binaries aside and
/// `cargo install` them again from the repository at `from`.
pub fn self_update(from: &Path, editor: bool, cargo_args: &[String]) -> u8 {
    use crate::{EXIT_IO, EXIT_USAGE};
    let crates: Vec<&str> = if editor {
        vec!["isoline-cli", "isoline-editor"]
    } else {
        vec!["isoline-cli"]
    };
    for c in &crates {
        if !from.join("crates").join(c).join("Cargo.toml").is_file() {
            errln!(
                "error: {} is not an isoline repository (no crates/{c}/Cargo.toml)",
                from.display()
            );
            return EXIT_USAGE;
        }
    }
    let Some(bin) = cargo_bin_dir() else {
        errln!("error: cannot tell where cargo installs binaries: set CARGO_INSTALL_ROOT");
        return EXIT_IO;
    };
    let names = &binaries()[..crates.len()];
    let moved = match set_aside(&bin, names) {
        Ok(m) => m,
        Err(e) => {
            errln!("error: {e}");
            return EXIT_IO;
        }
    };
    for (_, to) in &moved {
        errln!("    moved aside  {}", to.display());
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    for c in &crates {
        let status = std::process::Command::new(&cargo)
            .arg("install")
            .arg("--path")
            .arg(from.join("crates").join(c))
            .args(cargo_args)
            .status();
        let ok = matches!(&status, Ok(s) if s.success());
        if !ok {
            restore(&moved);
            match status {
                Err(e) => errln!("error: could not run cargo: {e}"),
                Ok(s) => errln!("error: cargo install of {c} failed ({s})"),
            }
            return EXIT_IO;
        }
    }
    sweep(&bin);
    errln!(
        "      updated  {}\n         next  reconnect MCP clients (Claude Code: /mcp → \
         reconnect) and restart the language server; reopen the editor",
        bin.display()
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(test: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "isoline-install-test-{}-{test}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn sweep_deletes_only_the_old_copies() {
        let d = scratch("sweep");
        let [cli, editor] = binaries();
        let keep = [
            cli.clone(),
            editor.clone(),
            format!("{cli}{OLD}"),
            format!("other{OLD}1"),
            "notes.txt".into(),
        ];
        let gone = [format!("{cli}{OLD}1764000000"), format!("{editor}{OLD}5-1")];
        for f in keep.iter().chain(&gone) {
            std::fs::write(d.join(f), "x").unwrap();
        }
        assert_eq!(sweep(&d), 2);
        for f in &keep {
            assert!(d.join(f).exists(), "{f} was deleted");
        }
        for f in &gone {
            assert!(!d.join(f).exists(), "{f} is still there");
        }
        // A missing directory is no error.
        assert_eq!(sweep(&d.join("missing")), 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn set_aside_and_restore() {
        let d = scratch("aside");
        let [cli, _] = binaries();
        std::fs::write(d.join(&cli), "old").unwrap();
        let moved = set_aside(&d, &binaries()).unwrap();
        assert_eq!(moved.len(), 1, "only the binary that exists moves");
        assert!(!d.join(&cli).exists());
        assert!(is_old(moved[0].1.file_name().unwrap().to_str().unwrap()));
        restore(&moved);
        assert_eq!(std::fs::read_to_string(d.join(&cli)).unwrap(), "old");
        // A binary that was replaced is not put back over the new one.
        let moved = set_aside(&d, &binaries()).unwrap();
        std::fs::write(d.join(&cli), "new").unwrap();
        restore(&moved);
        assert_eq!(std::fs::read_to_string(d.join(&cli)).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The stale-binary detection (#157): a new file at the path, as a
    /// reinstall leaves it, is noticed; the same file is not.
    #[test]
    fn a_replaced_binary_is_stale() {
        let d = scratch("stale");
        let exe = d.join("isoline-bin");
        std::fs::write(&exe, "version one").unwrap();
        let w = BinaryWatch::new(exe.clone());
        assert!(!w.stale());
        std::thread::sleep(EVERY);
        assert!(!w.stale(), "an untouched binary is not stale");
        // Moved aside and a new one written in its place.
        std::fs::rename(&exe, d.join("isoline-bin.old-1")).unwrap();
        std::fs::write(&exe, "version two, longer").unwrap();
        std::thread::sleep(EVERY);
        assert!(w.stale());
        // It stays stale, even if the file goes away.
        std::fs::remove_file(&exe).unwrap();
        assert!(w.stale());
        assert!(
            w.notice("MCP server", "Reconnect it.")
                .contains("Reconnect it.")
        );
        // A binary whose file was never found is never stale.
        let none = BinaryWatch::new(d.join("missing"));
        assert!(!none.stale());
        let _ = std::fs::remove_dir_all(&d);
    }
}
