//! `isoline watch`: rebuild on change (debounced), keep going on errors.

use std::collections::BTreeSet;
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
        // Watch every directory that holds a graph or the manifest.
        let mut dirs: BTreeSet<PathBuf> = targets
            .iter()
            .filter_map(|t| t.graph.parent().map(canon))
            .collect();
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
                    for p in ev.paths.iter().filter(|p| is_relevant(p)) {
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
