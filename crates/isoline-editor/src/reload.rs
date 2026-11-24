//! Reload when the open file changes on disk (#103, docs/design/editor.md).
//!
//! The pure parts, which `App` runs:
//!
//! - [`Watch`]: polls the open file's stamp (mtime and length) like the
//!   image reload (#70), then compares a content hash, so the editor's own
//!   saves, and writes of the same text, never count as a change;
//! - [`merge`]: a line-based three-way merge (base = the text last loaded
//!   or saved, ours = the buffer, theirs = the disk);
//! - [`map_offset`]: carries the cursor (or a node editor's region) from the
//!   old text to the new by line, so a reload keeps it on the same line;
//! - [`diff`]: the "show diff" lines of the conflict dialog.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use isoline_io::FileStamp;

/// How often the editor looks at the open file.
pub const POLL: Duration = Duration::from_millis(500);

/// The undo label of a reload or a merge.
pub const LABEL: &str = "external edit";

/// The content hash the watch compares.
pub fn hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// What a look at the file found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Nothing new (or only the stamp changed: same text).
    Same,
    /// Other text than last loaded or saved.
    Changed(String),
    /// Gone (deleted or renamed) after it had been there.
    Deleted,
    /// Back after being deleted, with the text it had.
    Back,
}

/// What `disk` (the file's text, `None` when it is missing) means, when the
/// last text loaded or saved hashed to `known` and the file `existed` then.
pub fn classify(known: u64, existed: bool, disk: Option<&str>) -> Seen {
    match disk {
        None if existed => Seen::Deleted,
        None => Seen::Same,
        Some(t) if hash(t) == known => {
            if existed {
                Seen::Same
            } else {
                Seen::Back
            }
        }
        Some(t) => Seen::Changed(t.to_string()),
    }
}

/// The open file as the editor last saw it.
#[derive(Debug)]
pub struct Watch {
    stamp: Option<FileStamp>,
    /// Hash of the text last loaded, saved or seen on disk.
    hash: u64,
    /// Whether the file was there then.
    exists: bool,
    /// It was there and went away: the buffer is marked "deleted on disk".
    deleted: bool,
    /// A new stamp seen at the last poll: it is read once it holds still
    /// for a poll, so a write in progress is not read half done.
    settling: Option<Option<FileStamp>>,
    checked: Instant,
}

impl Watch {
    /// Watch `path`, whose text on disk is `text` (just loaded or saved).
    /// A path with no file yet (a new graph named on the command line) is
    /// not "deleted".
    pub fn new(path: Option<&Path>, text: &str) -> Watch {
        let stamp = path.and_then(FileStamp::of);
        Watch {
            exists: stamp.is_some(),
            stamp,
            hash: hash(text),
            deleted: false,
            settling: None,
            checked: Instant::now(),
        }
    }

    /// The editor wrote `text` to `path` (or loaded it from there): that is
    /// the disk's text now, so it is no change.
    pub fn saw(&mut self, path: &Path, text: &str) {
        *self = Watch::new(Some(path), text);
    }

    /// The disk text is `text` from now on (a reload, a merge, or "keep
    /// mine" after a conflict, whose save overwrites it).
    pub fn accept(&mut self, text: &str) {
        self.hash = hash(text);
        self.exists = true;
        self.deleted = false;
    }

    /// The file was deleted or renamed away since it was loaded.
    pub fn deleted(&self) -> bool {
        self.deleted
    }

    /// Look at `path` if [`POLL`] has passed since the last look at `now`.
    /// A changed stamp is read once it holds still for one more poll.
    pub fn poll(&mut self, path: &Path, now: Instant) -> Seen {
        if now.saturating_duration_since(self.checked) < POLL {
            return Seen::Same;
        }
        self.checked = now;
        let stamp = FileStamp::of(path);
        if stamp == self.stamp {
            self.settling = None;
            return Seen::Same;
        }
        if self.settling != Some(stamp) {
            self.settling = Some(stamp);
            return Seen::Same;
        }
        self.settling = None;
        let disk = match std::fs::read_to_string(path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            // Locked or half-written: look again next time.
            Err(_) => return Seen::Same,
        };
        self.stamp = stamp;
        let seen = classify(self.hash, self.exists, disk.as_deref());
        match &seen {
            Seen::Deleted => {
                self.exists = false;
                self.deleted = true;
            }
            Seen::Back => {
                self.exists = true;
                self.deleted = false;
            }
            Seen::Changed(t) => self.accept(t),
            Seen::Same => {}
        }
        seen
    }

    /// Before a save: the file's text when it differs from what the editor
    /// last loaded or saved (another program wrote it, and no reload has
    /// happened yet). `None` when it is the same or missing.
    pub fn newer(&self, path: &Path) -> Option<String> {
        let t = std::fs::read_to_string(path).ok()?;
        (hash(&t) != self.hash).then_some(t)
    }
}

// ---- line diff --------------------------------------------------------------

/// The lines of `text`, each with its `\n`, so they join back to `text`.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Edits further apart than this are not searched for matches: the middle
/// counts as replaced, which a merge treats as one change.
const MAX_EDITS: usize = 2000;

/// The matched lines of a longest common subsequence of `a` and `b`, as
/// `(index in a, index in b)` pairs in order (Myers' diff).
fn matches<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let mut out: Vec<_> = (0..pre).map(|i| (i, i)).collect();
    out.extend(myers(ma, mb).into_iter().map(|(i, j)| (i + pre, j + pre)));
    out.extend((0..suf).map(|k| (a.len() - suf + k, b.len() - suf + k)));
    out
}

fn myers<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let max = (n + m) as usize;
    let off = max as isize;
    let mut v = vec![0isize; 2 * max + 2];
    // `trace[d]`: the furthest x on each diagonal k in -d..=d before round d.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut done = false;
    for d in 0..=max.min(MAX_EDITS) as isize {
        trace.push(v[(off - d) as usize..=(off + d) as usize].to_vec());
        let mut k = -d;
        while k <= d {
            let i = (k + off) as usize;
            let mut x = if k == -d || (k != d && v[i - 1] < v[i + 1]) {
                v[i + 1]
            } else {
                v[i - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[i] = x;
            if x >= n && y >= m {
                done = true;
                break;
            }
            k += 2;
        }
        if done {
            break;
        }
    }
    if !done {
        return Vec::new();
    }
    let get = |d: isize, k: isize| trace[d as usize][(k + d) as usize];
    let mut pairs = Vec::new();
    let (mut x, mut y) = (n, m);
    for d in (0..trace.len() as isize).rev() {
        let k = x - y;
        let (px, py) = if d == 0 {
            (0, 0)
        } else {
            let pk = if k == -d || (k != d && get(d, k - 1) < get(d, k + 1)) {
                k + 1
            } else {
                k - 1
            };
            let px = get(d, pk);
            (px, px - pk)
        };
        // The snake after the step from (px, py).
        let (sx, sy) = if d == 0 {
            (0, 0)
        } else if x - y == px - py + 1 {
            (px + 1, py)
        } else {
            (px, py + 1)
        };
        while x > sx && y > sy {
            x -= 1;
            y -= 1;
            pairs.push((x as usize, y as usize));
        }
        x = px;
        y = py;
    }
    pairs.reverse();
    pairs
}

/// For each line of `a`, the line of `b` it matches, if any.
fn line_matches(a: &[&str], b: &[&str]) -> Vec<Option<usize>> {
    let mut m = vec![None; a.len()];
    for (i, j) in matches(a, b) {
        m[i] = Some(j);
    }
    m
}

// ---- merge ------------------------------------------------------------------

/// A place where both sides changed the same lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    /// Line ranges in base, ours and theirs.
    pub base: Range<usize>,
    pub ours: Range<usize>,
    pub theirs: Range<usize>,
}

/// The result of [`merge`]. On a conflict, `text` keeps our lines there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Merged {
    pub text: String,
    pub conflicts: Vec<Conflict>,
}

/// Merge the changes from `base` to `theirs` into `ours`, line by line
/// (diff3): a stretch changed on one side only takes that side; one changed
/// the same way on both sides is taken once; one changed differently on
/// both sides (touching or overlapping lines) is a conflict.
pub fn merge(base: &str, ours: &str, theirs: &str) -> Merged {
    let (b, o, t) = (lines(base), lines(ours), lines(theirs));
    let (mo, mt) = (line_matches(&b, &o), line_matches(&b, &t));
    let mut text = String::with_capacity(ours.len().max(theirs.len()));
    let mut conflicts = Vec::new();
    let (mut i, mut a, mut c) = (0, 0, 0);
    loop {
        // The next base line both sides kept.
        let stable = (i..b.len()).find_map(|j| Some((j, mo[j]?, mt[j]?)));
        let (j, ae, ce) = stable.unwrap_or((b.len(), o.len(), t.len()));
        if (j, ae, ce) != (i, a, c) {
            let (bs, os, ts) = (&b[i..j], &o[a..ae], &t[c..ce]);
            let take = if os == bs {
                ts
            } else if ts == bs || os == ts {
                os
            } else {
                conflicts.push(Conflict {
                    base: i..j,
                    ours: a..ae,
                    theirs: c..ce,
                });
                os
            };
            text.extend(take.iter().copied());
        }
        let Some(_) = stable else {
            break;
        };
        text.push_str(b[j]);
        (i, a, c) = (j + 1, ae + 1, ce + 1);
    }
    Merged { text, conflicts }
}

// ---- state mapping ----------------------------------------------------------

/// Byte offset `at` of `old` carried to `new`: the same column on the line
/// that line became (its match, or as far past the last matched line
/// before it), clamped to that line and to a char boundary.
pub fn map_offset(old: &str, new: &str, at: usize) -> usize {
    if old == new {
        return at.min(new.len());
    }
    let at = at.min(old.len());
    let (ol, nl) = (lines(old), lines(new));
    let mut line = 0;
    let mut start = 0;
    for (k, l) in ol.iter().enumerate() {
        if at < start + l.len() || k + 1 == ol.len() {
            line = k;
            break;
        }
        start += l.len();
    }
    let col = at - start;
    if nl.is_empty() {
        return 0;
    }
    let m = line_matches(&ol, &nl);
    let target = match m.get(line).copied().flatten() {
        Some(j) => j,
        None => {
            let before = (0..line).rev().find_map(|k| m[k].map(|j| (k, j)));
            match before {
                Some((k, j)) => j + (line - k),
                None => line,
            }
        }
    }
    .min(nl.len() - 1);
    let start: usize = nl[..target].iter().map(|l| l.len()).sum();
    let content = nl[target].trim_end_matches(['\n', '\r']).len();
    crate::history::clamp_cursor(new, start + col.min(content))
}

/// Whether going from `old` to `new` changes the lines that bytes
/// `range` of `old` lie on (#104): one of them is changed or removed, or
/// lines are inserted between two of them. Lines inserted just above or
/// below them do not count.
pub fn touches(old: &str, new: &str, range: (usize, usize)) -> bool {
    if old == new {
        return false;
    }
    let (ol, nl) = (lines(old), lines(new));
    if ol.is_empty() {
        return true;
    }
    let line_of = |at: usize| {
        let mut start = 0;
        for (k, l) in ol.iter().enumerate() {
            if at < start + l.len() {
                return k;
            }
            start += l.len();
        }
        ol.len() - 1
    };
    let (a, b) = (line_of(range.0.min(range.1)), line_of(range.0.max(range.1)));
    let m = line_matches(&ol, &nl);
    let mut prev: Option<usize> = None;
    for &mk in &m[a..=b] {
        let Some(j) = mk else {
            return true;
        };
        if prev.is_some_and(|p| j != p + 1) {
            return true;
        }
        prev = Some(j);
    }
    false
}

// ---- show diff --------------------------------------------------------------

/// A line of [`diff`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// In both (context).
    Same(String),
    /// Only in the first text (the buffer).
    Ours(String),
    /// Only in the second (the disk).
    Theirs(String),
    /// Unchanged lines left out.
    Skip(usize),
}

/// The lines that differ between `ours` and `theirs`, with `context`
/// unchanged lines around each change; longer unchanged runs are skipped.
pub fn diff(ours: &str, theirs: &str, context: usize) -> Vec<Line> {
    let (o, t) = (lines(ours), lines(theirs));
    let strip = |l: &str| l.trim_end_matches(['\n', '\r']).to_string();
    let mut all = Vec::new();
    let (mut a, mut b) = (0, 0);
    for (i, j) in matches(&o, &t).into_iter().chain([(o.len(), t.len())]) {
        all.extend(o[a..i].iter().map(|l| Line::Ours(strip(l))));
        all.extend(t[b..j].iter().map(|l| Line::Theirs(strip(l))));
        if i < o.len() {
            all.push(Line::Same(strip(o[i])));
        }
        (a, b) = (i + 1, j + 1);
    }
    let changed: Vec<usize> = (0..all.len())
        .filter(|&k| !matches!(all[k], Line::Same(_)))
        .collect();
    let near = |k: usize| changed.iter().any(|&c| c.abs_diff(k) <= context);
    let mut out = Vec::new();
    let mut skipped = 0;
    for (k, l) in all.into_iter().enumerate() {
        if matches!(l, Line::Same(_)) && !near(k) {
            skipped += 1;
            continue;
        }
        if skipped > 0 {
            out.push(Line::Skip(skipped));
            skipped = 0;
        }
        out.push(l);
    }
    if skipped > 0 {
        out.push(Line::Skip(skipped));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "param a = 1.0\nparam b = 2.0\nlet c = a + b\nlet d = c * 2.0\nout o = d\n";

    #[test]
    fn matches_are_a_longest_common_subsequence() {
        let a: Vec<char> = "ABCABBA".chars().collect();
        let b: Vec<char> = "CBABAC".chars().collect();
        let m = matches(&a, &b);
        assert_eq!(m.len(), 4);
        assert!(m.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        assert!(m.iter().all(|&(i, j)| a[i] == b[j]));
        assert_eq!(matches::<char>(&[], &['a']), []);
        assert_eq!(matches(&['a', 'b'], &['a', 'b']), [(0, 0), (1, 1)]);
    }

    #[test]
    fn a_change_on_one_side_takes_that_side() {
        let theirs = BASE.replace("1.0", "5.0");
        assert_eq!(merge(BASE, BASE, &theirs).text, theirs);
        assert_eq!(merge(BASE, &theirs, BASE).text, theirs);
        let both = merge(BASE, &theirs, &theirs);
        assert_eq!((both.text, both.conflicts), (theirs, vec![]));
    }

    #[test]
    fn a_non_overlapping_merge_keeps_both_changes() {
        let ours = BASE.replace("let d = c * 2.0", "let d = c * 3.0");
        let theirs = BASE.replace("param a = 1.0", "param a = 7.0") + "out p = c\n";
        let m = merge(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty());
        assert_eq!(
            m.text,
            "param a = 7.0\nparam b = 2.0\nlet c = a + b\nlet d = c * 3.0\nout o = d\nout p = c\n"
        );
        // Lines removed on one side and changed nearby on the other.
        let ours = BASE.replace("param b = 2.0\n", "");
        let theirs = BASE.replace("out o = d", "out o = c");
        let m = merge(BASE, &ours, &theirs);
        assert!(m.conflicts.is_empty());
        assert_eq!(
            m.text,
            "param a = 1.0\nlet c = a + b\nlet d = c * 2.0\nout o = c\n"
        );
    }

    #[test]
    fn overlapping_changes_conflict_and_keep_ours() {
        let ours = BASE.replace("let c = a + b", "let c = a - b");
        let theirs = BASE.replace("let c = a + b", "let c = a * b");
        let m = merge(BASE, &ours, &theirs);
        assert_eq!(m.text, ours);
        assert_eq!(
            m.conflicts,
            [Conflict {
                base: 2..3,
                ours: 2..3,
                theirs: 2..3
            }]
        );
        // Both adding at the end conflicts too.
        let m = merge(
            BASE,
            &(BASE.to_string() + "a\n"),
            &(BASE.to_string() + "b\n"),
        );
        assert_eq!(m.conflicts.len(), 1);
    }

    #[test]
    fn the_cursor_stays_on_its_line() {
        // Cursor on `let c` (line 2), column 4.
        let at = BASE.find("let c").unwrap() + 4;
        // Two lines inserted above: still on `let c`, same column.
        let new = format!("param x = 0.0\nparam y = 0.0\n{BASE}");
        let m = map_offset(BASE, &new, at);
        assert_eq!(&new[m - 4..m + 1], "let c");
        // Its own line changed: the same line number past the last match.
        let new = BASE.replace("let c = a + b", "let cc = a + b + 1.0");
        let m = map_offset(BASE, &new, at);
        assert_eq!(&new[m - 4..m], "let ");
        // A line removed above it.
        let new = BASE.replace("param a = 1.0\n", "");
        assert_eq!(map_offset(BASE, &new, at), new.find("let c").unwrap() + 4);
        // Clamped onto a shorter line and to the end.
        let short = "a\nb\n";
        assert_eq!(map_offset("abcdef\nb\n", short, 5), 1);
        assert_eq!(map_offset(BASE, "", 10), 0);
        assert_eq!(map_offset(BASE, BASE, 10), 10);
    }

    #[test]
    fn the_editors_own_save_is_not_a_change() {
        let k = hash("x\n");
        assert_eq!(classify(k, true, Some("x\n")), Seen::Same);
        assert_eq!(classify(k, true, Some("y\n")), Seen::Changed("y\n".into()));
        assert_eq!(classify(k, true, None), Seen::Deleted);
        assert_eq!(classify(k, false, None), Seen::Same);
        assert_eq!(classify(k, false, Some("x\n")), Seen::Back);
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("isoline-reload-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    /// Two polls: one to see the new stamp, one to read it once it holds.
    fn look(w: &mut Watch, p: &Path, t: &mut Instant) -> Seen {
        *t += POLL;
        let first = w.poll(p, *t);
        if first != Seen::Same {
            return first;
        }
        *t += POLL;
        w.poll(p, *t)
    }

    #[test]
    fn the_watch_sees_other_writes_but_not_its_own() {
        let p = temp("own.isoline");
        std::fs::write(&p, "a\n").unwrap();
        let mut w = Watch::new(Some(&p), "a\n");
        let mut t = Instant::now();
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        // The editor's own save.
        std::fs::write(&p, "a\nb\n").unwrap();
        w.saw(&p, "a\nb\n");
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        assert!(w.newer(&p).is_none());
        // Same text written by someone else: no change either.
        std::fs::write(&p, "a\nb\n").unwrap();
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        // Another program's write.
        std::fs::write(&p, "a\nb\nc\n").unwrap();
        assert_eq!(w.newer(&p).as_deref(), Some("a\nb\nc\n"));
        assert_eq!(look(&mut w, &p, &mut t), Seen::Changed("a\nb\nc\n".into()));
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn a_rename_on_disk_marks_the_buffer_deleted() {
        let p = temp("renamed.isoline");
        let q = temp("renamed-to.isoline");
        std::fs::write(&p, "a\n").unwrap();
        let mut w = Watch::new(Some(&p), "a\n");
        let mut t = Instant::now();
        std::fs::rename(&p, &q).unwrap();
        assert_eq!(look(&mut w, &p, &mut t), Seen::Deleted);
        assert!(w.deleted());
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        // Renamed back: there again, unchanged.
        std::fs::rename(&q, &p).unwrap();
        assert_eq!(look(&mut w, &p, &mut t), Seen::Back);
        assert!(!w.deleted());
        // Saving recreates a deleted file without counting as a change.
        std::fs::remove_file(&p).unwrap();
        assert_eq!(look(&mut w, &p, &mut t), Seen::Deleted);
        std::fs::write(&p, "a\nz\n").unwrap();
        w.saw(&p, "a\nz\n");
        assert!(!w.deleted());
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        std::fs::remove_file(&p).unwrap();
        // A path with no file yet is not "deleted".
        let mut w = Watch::new(Some(&p), "");
        assert_eq!(look(&mut w, &p, &mut t), Seen::Same);
        assert!(!w.deleted());
    }

    #[test]
    fn the_diff_shows_changes_with_context() {
        let theirs = BASE.replace("let d = c * 2.0", "let d = c * 9.0");
        let d = diff(BASE, &theirs, 1);
        assert_eq!(
            d,
            [
                Line::Skip(2),
                Line::Same("let c = a + b".into()),
                Line::Ours("let d = c * 2.0".into()),
                Line::Theirs("let d = c * 9.0".into()),
                Line::Same("out o = d".into()),
            ]
        );
        assert!(
            diff(BASE, BASE, 2)
                .iter()
                .all(|l| matches!(l, Line::Skip(_)))
        );
    }

    #[test]
    fn touches_only_the_protected_lines() {
        let old = "a\nb\nc\nd\n";
        let at = |line: usize| {
            old.split_inclusive('\n')
                .take(line)
                .map(str::len)
                .sum::<usize>()
        };
        // Lines b..c protected.
        let r = (at(1), at(2) + 1);
        assert!(!touches(old, old, r));
        assert!(!touches(old, "a\nb\nc\nd\ne\n", r), "append below");
        assert!(!touches(old, "x\na\nb\nc\nd\n", r), "insert above");
        assert!(!touches(old, "a\nb\nc\nX\n", r), "change another line");
        assert!(!touches(old, "a\nnew\nb\nc\nd\n", r), "insert right above");
        assert!(touches(old, "a\nB\nc\nd\n", r), "change a protected line");
        assert!(touches(old, "a\nc\nd\n", r), "remove one");
        assert!(touches(old, "a\nb\nnew\nc\nd\n", r), "insert between them");
        // A collapsed cursor protects its line.
        assert!(touches(old, "a\nb2\nc\nd\n", (at(1) + 1, at(1) + 1)));
        assert!(!touches(old, "a\nb\nc2\nd\n", (at(1) + 1, at(1) + 1)));
    }
}
