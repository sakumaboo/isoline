//! `isoline watch`: rebuild on change (debounced), keep going on errors.
//!
//! A graph is rebuilt when its file changes, and when an image file it reads
//! (`image("x.png")`, docs/design/compiler.md) changes, appears or disappears:
//! the folder of every image is watched too.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use notify::{RecursiveMode, Watcher};

use super::build::{Baker, BuildArgs, Target, build_targets, find_manifest, resolve_targets};
use crate::term::Term;
use crate::{EXIT_IO, EXIT_USAGE};

const DEBOUNCE: Duration = Duration::from_millis(100);

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// A file's canonical path even when it does not exist (yet): its folder,
/// canonicalised, joined with its name. Image paths and event paths are
/// compared in this form.
fn canon_file(p: &Path) -> PathBuf {
    match (p.parent(), p.file_name()) {
        (Some(dir), Some(name)) => {
            let dir = if dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                dir
            };
            canon(dir).join(name)
        }
        _ => canon(p),
    }
}

/// For each image file (by [`canon_file`]), the graphs (by [`canon`]) that
/// read it.
fn image_readers(deps: &BTreeMap<PathBuf, Vec<PathBuf>>) -> BTreeMap<PathBuf, BTreeSet<PathBuf>> {
    let mut out: BTreeMap<PathBuf, BTreeSet<PathBuf>> = BTreeMap::new();
    for (graph, images) in deps {
        for img in images {
            out.entry(canon_file(img)).or_default().insert(canon(graph));
        }
    }
    out
}

fn is_relevant(p: &Path) -> bool {
    p.extension().is_some_and(|e| e == "isoline")
        || p.file_name()
            .is_some_and(|n| n == isoline_io::MANIFEST_NAME)
}

pub fn run(args: &BuildArgs) -> u8 {
    let term = Term::new(args.message_format);
    let baker = Baker::default();
    let (tx, rx) = mpsc::channel();
    let mut watcher = match notify::recommended_watcher(move |ev: notify::Result<notify::Event>| {
        let _ = tx.send(ev);
    }) {
        Ok(w) => w,
        Err(e) => {
            term.verb("error", format!("cannot watch files: {e}"));
            return EXIT_IO;
        }
    };
    let mut watched: BTreeSet<PathBuf> = BTreeSet::new();
    let mut changed: Option<BTreeSet<PathBuf>> = None; // None = rebuild everything
    loop {
        // (Re)resolve the manifest and targets every round so new files are picked up.
        let manifest = match find_manifest(args.manifest.as_deref()) {
            Ok(m) => m,
            Err(e) => {
                term.verb("error", e);
                None
            }
        };
        let targets = match resolve_targets(args, manifest.as_ref()) {
            Ok(t) => t,
            Err((code, msg)) => {
                term.verb("error", &msg);
                if code == EXIT_USAGE && watched.is_empty() {
                    return code;
                }
                Vec::new()
            }
        };
        let todo: Vec<Target> = match &changed {
            None => targets.clone(),
            Some(set) => targets
                .iter()
                .filter(|t| set.contains(&canon(&t.graph)))
                .cloned()
                .collect(),
        };
        if !todo.is_empty() {
            build_targets(&term, &baker, &todo, &args.compile);
        }
        // Watch every directory that holds a graph, an image a graph reads
        // or the manifest.
        let readers = image_readers(&baker.image_deps());
        let mut dirs: BTreeSet<PathBuf> = targets
            .iter()
            .filter_map(|t| t.graph.parent().map(canon))
            .collect();
        dirs.extend(
            readers
                .keys()
                .filter_map(|p| p.parent().map(Path::to_path_buf))
                .filter(|d| d.is_dir()),
        );
        dirs.extend(args.paths.iter().filter(|p| p.is_dir()).map(|p| canon(p)));
        if let Some(m) = &manifest {
            dirs.insert(canon(&m.dir));
        }
        for d in &dirs {
            if !watched.contains(d) {
                let mode = if args.paths.iter().any(|p| canon(p) == *d) {
                    RecursiveMode::Recursive
                } else {
                    RecursiveMode::NonRecursive
                };
                if let Err(e) = watcher.watch(d, mode) {
                    term.verb("error", format!("cannot watch {}: {e}", d.display()));
                    return EXIT_IO;
                }
                watched.insert(d.clone());
            }
        }
        term.verb(
            "watching",
            format!("{} graph(s) · Ctrl+C to stop", targets.len()),
        );
        // Wait for a relevant change, then debounce.
        let mut set = BTreeSet::new();
        let mut manifest_changed = false;
        loop {
            let timeout = if set.is_empty() && !manifest_changed {
                Duration::from_secs(3600)
            } else {
                DEBOUNCE
            };
            match rx.recv_timeout(timeout) {
                Ok(Ok(ev)) => {
                    if matches!(ev.kind, notify::EventKind::Access(_)) {
                        continue;
                    }
                    for p in &ev.paths {
                        if let Some(graphs) = readers.get(&canon_file(p)) {
                            set.extend(graphs.iter().cloned());
                        }
                        if !is_relevant(p) {
                            continue;
                        }
                        if p.file_name()
                            .is_some_and(|n| n == isoline_io::MANIFEST_NAME)
                        {
                            manifest_changed = true;
                        } else {
                            set.insert(canon(p));
                        }
                    }
                }
                Ok(Err(e)) => term.verb("warning", format!("watch error: {e}")),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !set.is_empty() || manifest_changed {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return EXIT_IO,
            }
        }
        changed = if manifest_changed { None } else { Some(set) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_map_to_the_graphs_that_read_them() {
        let dir = std::env::temp_dir().join(format!("isoline-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.isoline"), dir.join("b.isoline"));
        let mut deps = BTreeMap::new();
        // `rock.png` does not exist yet: it is still watched, so creating
        // it rebuilds `a`.
        deps.insert(a.clone(), vec![dir.join("rock.png"), dir.join("h.exr")]);
        deps.insert(b.clone(), vec![dir.join("h.exr")]);
        let r = image_readers(&deps);
        let rock = r.get(&canon_file(&dir.join("rock.png"))).unwrap();
        assert_eq!(rock.iter().collect::<Vec<_>>(), [&canon(&a)]);
        assert_eq!(r[&canon_file(&dir.join("h.exr"))].len(), 2);
        assert!(!r.contains_key(&canon_file(&dir.join("other.png"))));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
