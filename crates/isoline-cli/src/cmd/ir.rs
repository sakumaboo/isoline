use std::path::Path;

use crate::term::{MessageFormat, Term};
use crate::{CompileArgs, EXIT_DIAGNOSTICS, EXIT_IO};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Default)]
pub enum Emit {
    /// The optimised scalar SSA IR
    #[default]
    Ir,
    /// The generated WGSL compute shader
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
        // A graph with passes prints each pass, then `main` (§19.6).
        Emit::Ir => print!("{program}"),
        Emit::Wgsl if !gpu_program.is_single() => {
            term.verb(
                "error",
                format!(
                    "{}: this graph has passes, which the GPU backend cannot compile yet; `--emit ir` shows its stages",
                    l.display
                ),
            );
            return EXIT_DIAGNOSTICS;
        }
        // What the GPU bakes: non-structural params read from uniform slots.
        Emit::Wgsl => print!("{}", isoline_gpu::wgsl::generate(&gpu_program.main)),
    }
    0
}
