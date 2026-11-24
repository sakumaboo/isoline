//! The documentation stays true to the code.
//!
//! - Every ```` ```isoline ```` block in the docs is real: one whose first line
//!   is `// examples/X.isoline …` must be that example file word for word (the
//!   golden tests bake it); one whose first line is `// from examples/X.isoline`
//!   must be a run of lines of that file; any other block must compile with no
//!   errors, as `isoline check` would. Write fragments that are not a graph
//!   (grammar, diagnostics, partial code) as ```` ```text ````.
//! - Every relative link points at a file that exists, and its `#anchor`, if
//!   any, at a heading of that file. A link from `docs/` must stay inside
//!   `docs/`, because the mdBook site only has those files: link to the rest of
//!   the repository with a `https://github.com/…` URL.

use std::path::{Path, PathBuf};

use isoline_lang::{Options, compile};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// The Markdown files the checks cover.
fn markdown_files() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "md") {
                out.push(p);
            }
        }
    }
    let r = root();
    let mut v: Vec<PathBuf> = ["README.md", "CONTRIBUTING.md", "SECURITY.md"]
        .iter()
        .map(|f| r.join(f))
        .collect();
    v.push(r.join("editors/vscode/README.md"));
    walk(&r.join("docs"), &mut v);
    v.sort();
    v
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap().replace("\r\n", "\n")
}

/// The fenced code blocks of a Markdown file: (info string, first line number,
/// body).
fn code_blocks(src: &str) -> Vec<(String, usize, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(String, usize, String, String)> = None;
    for (i, line) in src.lines().enumerate() {
        let t = line.trim_start();
        match &mut open {
            None => {
                if let Some(rest) = t.strip_prefix("```") {
                    let fence = "`".repeat(3 + rest.chars().take_while(|c| *c == '`').count());
                    let info = rest.trim_start_matches('`').trim().to_string();
                    open = Some((info, i + 2, String::new(), fence));
                }
            }
            Some((info, at, body, fence)) => {
                if t.starts_with(fence.as_str()) && t.trim_start_matches('`').trim().is_empty() {
                    blocks.push((std::mem::take(info), *at, std::mem::take(body)));
                    open = None;
                } else {
                    body.push_str(line);
                    body.push('\n');
                }
            }
        }
    }
    blocks
}

/// The text of a Markdown file outside fenced code blocks, line by line, with
/// the line numbers.
fn prose(src: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut fence: Option<String> = None;
    for (i, line) in src.lines().enumerate() {
        let t = line.trim_start();
        match &fence {
            None => {
                if let Some(rest) = t.strip_prefix("```") {
                    fence = Some("`".repeat(3 + rest.chars().take_while(|c| *c == '`').count()));
                } else {
                    out.push((i + 1, line));
                }
            }
            Some(f) => {
                if t.starts_with(f.as_str()) && t.trim_start_matches('`').trim().is_empty() {
                    fence = None;
                }
            }
        }
    }
    out
}

/// A line without its inline code spans.
fn strip_code_spans(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find('`') {
        out.push_str(&rest[..at]);
        let ticks = rest[at..].chars().take_while(|c| *c == '`').count();
        let delim = "`".repeat(ticks);
        let after = &rest[at + ticks..];
        match after.find(delim.as_str()) {
            Some(end) => rest = &after[end + ticks..],
            None => {
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The anchors of a Markdown file's headings, as mdBook and GitHub make them:
/// lowercase, letters, digits, `-` and `_` kept, spaces as `-`, and `-1`,
/// `-2`, … for repeats.
fn anchors(src: &str) -> Vec<String> {
    let mut seen: std::collections::HashMap<String, usize> = Default::default();
    let mut out = Vec::new();
    for (_, line) in prose(src) {
        let Some(text) = line.strip_prefix('#') else {
            continue;
        };
        let text = text.trim_start_matches('#');
        if !text.starts_with(' ') {
            continue;
        }
        let id: String = text
            .trim()
            .chars()
            .filter_map(|c| {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    Some(c.to_lowercase().next().unwrap())
                } else if c.is_whitespace() {
                    Some('-')
                } else {
                    None
                }
            })
            .collect();
        let n = seen.entry(id.clone()).or_insert(0);
        out.push(if *n == 0 {
            id.clone()
        } else {
            format!("{id}-{n}")
        });
        *n += 1;
    }
    out
}

/// The targets of the inline links and images on a line of prose.
fn link_targets(line: &str) -> Vec<String> {
    let line = strip_code_spans(line);
    let mut out = Vec::new();
    let mut rest = line.as_str();
    while let Some(at) = rest.find("](") {
        let after = &rest[at + 2..];
        let Some(end) = after.find(')') else { break };
        out.push(after[..end].trim().to_string());
        rest = &after[end..];
    }
    out
}

#[test]
fn isoline_snippets_are_examples_or_compile() {
    let root = root();
    let mut failures = Vec::new();
    let mut checked = 0;
    for md in markdown_files() {
        let src = read(&md);
        let rel = md.strip_prefix(&root).unwrap().display().to_string();
        for (info, line, body) in code_blocks(&src) {
            if info != "isoline" {
                continue;
            }
            checked += 1;
            let at = format!("{rel}:{line}");
            let first = body.lines().next().unwrap_or_default();
            let example = |name: &str| -> Option<String> {
                let file = name.split_whitespace().next()?;
                std::fs::read_to_string(root.join(file))
                    .ok()
                    .map(|s| s.replace("\r\n", "\n"))
            };
            if let Some(name) = first.strip_prefix("// from ") {
                match example(name) {
                    Some(file) => {
                        let rest: Vec<&str> = body.lines().skip(1).collect();
                        let lines: Vec<&str> = file.lines().collect();
                        if rest.is_empty() || !lines.windows(rest.len()).any(|w| w == rest) {
                            failures.push(format!(
                                "{at}: not a run of lines of `{}`",
                                name.split_whitespace().next().unwrap_or_default()
                            ));
                        }
                    }
                    None => failures.push(format!("{at}: no file `{name}`")),
                }
            } else if first.starts_with("// examples/") {
                match example(&first[3..]) {
                    Some(file) if file == body => {}
                    Some(_) => failures.push(format!(
                        "{at}: differs from `{}`",
                        first[3..].split_whitespace().next().unwrap_or_default()
                    )),
                    None => failures.push(format!("{at}: no file for `{first}`")),
                }
            } else {
                let c = compile(
                    &body,
                    &Options {
                        images: isoline_cli::images_for(Some(&md)),
                        ..Options::default()
                    },
                );
                let errors: Vec<String> = c
                    .diagnostics
                    .iter()
                    .filter(|d| d.is_error())
                    .map(|d| format!("{} {}", d.code, d.message))
                    .collect();
                if !errors.is_empty() {
                    failures.push(format!("{at}: does not compile: {}", errors.join("; ")));
                }
            }
        }
    }
    assert!(checked > 10, "only {checked} isoline blocks found");
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn relative_links_resolve() {
    let root = root();
    let docs = root.join("docs");
    let mut failures = Vec::new();
    for md in markdown_files() {
        let src = read(&md);
        let rel = md.strip_prefix(&root).unwrap().display().to_string();
        let dir = md.parent().unwrap();
        for (n, line) in prose(&src) {
            for target in link_targets(line) {
                let at = format!("{rel}:{n}: `{target}`");
                if target.contains("://") || target.starts_with("mailto:") {
                    continue;
                }
                let (path, anchor) = match target.split_once('#') {
                    Some((p, a)) => (p, Some(a)),
                    None => (target.as_str(), None),
                };
                let file = if path.is_empty() {
                    md.clone()
                } else {
                    match dir.join(path).canonicalize() {
                        Ok(f) => f,
                        Err(_) => {
                            failures.push(format!("{at}: no such file"));
                            continue;
                        }
                    }
                };
                if md.starts_with(&docs) && !file.starts_with(&docs) {
                    failures.push(format!(
                        "{at}: leaves docs/, which the book does not publish; use a GitHub URL"
                    ));
                }
                if let Some(a) = anchor
                    && file.extension().is_some_and(|e| e == "md")
                    && !anchors(&read(&file)).iter().any(|h| h == a)
                {
                    failures.push(format!("{at}: no heading with this anchor"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Every page of the book is in `docs/SUMMARY.md`, so none is left out of
/// the site.
#[test]
fn every_page_is_in_the_summary() {
    let docs = root().join("docs");
    let summary = read(&docs.join("SUMMARY.md"));
    let listed: Vec<String> = prose(&summary)
        .into_iter()
        .flat_map(|(_, l)| link_targets(l))
        .collect();
    for md in markdown_files() {
        let Ok(rel) = md.strip_prefix(&docs) else {
            continue;
        };
        let rel = rel.display().to_string().replace('\\', "/");
        if rel == "SUMMARY.md" {
            continue;
        }
        assert!(
            listed.contains(&rel),
            "docs/{rel} is not in docs/SUMMARY.md"
        );
    }
}
