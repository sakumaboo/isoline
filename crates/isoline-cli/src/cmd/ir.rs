use std::path::Path;

use crate::term::{MessageFormat, Term};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum Emit {
    /// The optimised scalar SSA IR
    #[default]
    Ir,
    /// The generated WGSL compute shader (one per stage for a graph with passes)
    Wgsl,
}

pub fn run(file: &Path, emit: Emit, size: (u32, u32), args: &CompileArgs) -> u8 {
    let term = Term::new(MessageFormat::Human);
    let l = match super::load(&term, file, args, size, &[]) {
        Ok(l) => l,
        Err(e) => {
            term.verb("error", &e);
            return EXIT_IO;
        }
    };
    let (Some(program), Some(gpu_program)) = (&l.compiled.staged, &l.compiled.gpu_staged) else {
        return EXIT_DIAGNOSTICS;
    };
    match emit {
        // A graph with passes prints each pass, then `main` (docs/design/passes.md).
        Emit::Ir => out!("{program}"),
        // What the GPU bakes: non-structural params read from uniform slots.
        Emit::Wgsl if gpu_program.is_single() => {
            out!("{}", isoline_gpu::wgsl::generate(&gpu_program.main))
        }
        // One shader per stage (docs/design/passes.md): each pass, then `main`.
        Emit::Wgsl => {
            let n = gpu_program.passes.len();
            for (k, src) in isoline_gpu::wgsl::generate_staged(gpu_program)
                .iter()
                .enumerate()
            {
                match gpu_program.passes.get(k) {
                    Some(p) => outln!("// ==== pass {k} · {} ====", p.name),
                    None => outln!("// ==== main ===="),
                }
                out!("{src}");
                if k < n {
                    outln!();
                }
            }
        }
    }
    0
}
