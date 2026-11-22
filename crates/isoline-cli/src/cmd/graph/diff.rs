//! A unified diff of two texts, by lines (for `--dry-run`).

/// `old` → `new` as a unified diff with 3 lines of context, headed
/// `--- a/PATH` / `+++ b/PATH`. Empty when the texts are equal.
pub fn unified(path: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let ops = script(&a, &b);
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    const CTX: usize = 3;
    // Group the script into hunks: runs of changes with up to 2·CTX equal
    // lines between them.
    let mut i = 0;
    let mut prev_stop = 0;
    while i < ops.len() {
        if matches!(ops[i], Op::Eq(..)) {
            i += 1;
            continue;
        }
        let start = i.saturating_sub(CTX).max(prev_stop);
        let mut end = i;
        let mut eq_run = 0;
        let mut k = i;
        while k < ops.len() {
            if matches!(ops[k], Op::Eq(..)) {
                eq_run += 1;
                if eq_run > 2 * CTX {
                    break;
                }
            } else {
                eq_run = 0;
                end = k;
            }
            k += 1;
        }
        let stop = (end + 1 + CTX).min(ops.len());
        let hunk = &ops[start..stop];
        let (mut a0, mut b0) = (None, None);
        let (mut na, mut nb) = (0, 0);
        let mut body = String::new();
        for op in hunk {
            match *op {
                Op::Eq(x, y) => {
                    a0.get_or_insert(x);
                    b0.get_or_insert(y);
                    na += 1;
                    nb += 1;
                    body.push_str(&format!(" {}\n", a[x]));
                }
                Op::Del(x, y) => {
                    a0.get_or_insert(x);
                    b0.get_or_insert(y);
                    na += 1;
                    body.push_str(&format!("-{}\n", a[x]));
                }
                Op::Ins(x, y) => {
                    a0.get_or_insert(x);
                    b0.get_or_insert(y);
                    nb += 1;
                    body.push_str(&format!("+{}\n", b[y]));
                }
            }
        }
        let line = |s: Option<usize>, n: usize| match n {
            0 => s.unwrap_or(0),
            _ => s.unwrap_or(0) + 1,
        };
        out.push_str(&format!(
            "@@ -{},{na} +{},{nb} @@\n",
            line(a0, na),
            line(b0, nb)
        ));
        out.push_str(&body);
        i = stop;
        prev_stop = stop;
    }
    out
}

/// One step of an edit script: indices into the old and new line lists
/// (for an insertion, `.0` is where it goes in the old list; for a
/// deletion, `.1` in the new one).
#[derive(Clone, Copy, Debug)]
enum Op {
    Eq(usize, usize),
    Del(usize, usize),
    Ins(usize, usize),
}

/// The shortest edit script from `a` to `b`, by longest common subsequence
/// (graph files are small; the common prefix and suffix are trimmed first).
fn script(a: &[&str], b: &[&str]) -> Vec<Op> {
    let pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let suf = a[pre..]
        .iter()
        .rev()
        .zip(b[pre..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let (ma, mb) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, m) = (ma.len(), mb.len());
    // lcs[i][j]: LCS length of ma[i..], mb[j..].
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if ma[i] == mb[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops: Vec<Op> = (0..pre).map(|k| Op::Eq(k, k)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && ma[i] == mb[j] {
            ops.push(Op::Eq(pre + i, pre + j));
            i += 1;
            j += 1;
        } else if i < n && (j == m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push(Op::Del(pre + i, pre + j));
            i += 1;
        } else {
            ops.push(Op::Ins(pre + i, pre + j));
            j += 1;
        }
    }
    ops.extend((0..suf).map(|k| Op::Eq(pre + n + k, pre + m + k)));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_texts_have_no_diff() {
        assert_eq!(unified("f", "a\nb\n", "a\nb\n"), "");
    }

    #[test]
    fn a_change_shows_with_context() {
        let old = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
        let new = "1\n2\n3\n4\nfive\n6\n7\n8\n9\n";
        assert_eq!(
            unified("g.isoline", old, new),
            "--- a/g.isoline\n+++ b/g.isoline\n@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+five\n 6\n 7\n 8\n"
        );
    }

    #[test]
    fn insertions_and_far_apart_changes() {
        let old = (1..=20).map(|i| format!("{i}\n")).collect::<String>();
        let new = old.replace("2\n", "2\nnew\n").replace("19\n", "");
        let d = unified("g", &old, &new);
        assert_eq!(d.matches("@@").count(), 4, "{d}");
        assert!(d.contains("+new\n") && d.contains("-19\n"), "{d}");
    }

    #[test]
    fn insertion_into_an_empty_file() {
        assert_eq!(
            unified("g", "", "a\n"),
            "--- a/g\n+++ b/g\n@@ -0,0 +1,1 @@\n+a\n"
        );
    }
}
