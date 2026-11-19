//! Incremental builds (docs/DESIGN.md §13.1): a target is skipped when its
//! stamp file records the same build key and every output file still exists.
//!
//! The key hashes the isoline version, the optimised IR (which already folds in
//! the graph source, params, seed and size), the requested backend, and each
//! output's file name, format and bit depth. The hash is FNV-1a 64, which is
//! stable across platforms and toolchains.

use std::path::{Path, PathBuf};

pub struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv::new()
    }
}

impl Fnv {
    pub fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }

    pub fn write(&mut self, bytes: &[u8]) -> &mut Fnv {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // Field separator so ("ab","c") and ("a","bc") differ.
        self.0 ^= 0xff;
        self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        self
    }

    pub fn finish(&self) -> u64 {
        self.0
    }
}

/// `<out_dir>/.isoline/<graph>.stamp`
pub fn path(out_dir: &Path, graph_name: &str) -> PathBuf {
    out_dir.join(".isoline").join(format!("{graph_name}.stamp"))
}

/// Is the stamp at `stamp` for `key`, with all `files` present?
pub fn is_fresh(stamp: &Path, key: u64, files: &[PathBuf]) -> bool {
    let Ok(text) = std::fs::read_to_string(stamp) else {
        return false;
    };
    text.lines().next() == Some(format!("{key:016x}").as_str()) && files.iter().all(|f| f.is_file())
}

/// Record a successful build.
pub fn write(stamp: &Path, key: u64, files: &[PathBuf]) -> std::io::Result<()> {
    if let Some(dir) = stamp.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = format!("{key:016x}\n");
    for f in files {
        if let Some(name) = f.file_name() {
            text.push_str(&name.to_string_lossy());
            text.push('\n');
        }
    }
    std::fs::write(stamp, text)
}

/// Forget a stamp (after a failed build, so the next one retries).
pub fn remove(stamp: &Path) {
    let _ = std::fs::remove_file(stamp);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_is_stable_and_separates_fields() {
        // FNV-1a 64 of nothing (before the separator) is the offset basis.
        assert_eq!(Fnv::new().finish(), 0xcbf2_9ce4_8422_2325);
        let a = Fnv::new().write(b"ab").write(b"c").finish();
        let b = Fnv::new().write(b"a").write(b"bc").finish();
        assert_ne!(a, b);
        assert_eq!(a, Fnv::new().write(b"ab").write(b"c").finish());
    }
}
