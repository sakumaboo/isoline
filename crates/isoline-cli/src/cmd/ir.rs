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
    let (Some(program), Some(gpu_program)) = (&l.compiled.program, &l.compiled.gpu_program) else {
        return EXIT_DIAGNOSTICS;
    };
    match emit {
        Emit::Ir => print!("{program}"),
        // What the GPU bakes: non-structural params read from uniform slots.
        Emit::Wgsl => print!("{}", isoline_gpu::wgsl::generate(gpu_program)),
    }
    0
}
