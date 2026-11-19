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
    let Some(program) = &l.compiled.program else {
        return EXIT_DIAGNOSTICS;
    };
    match emit {
        Emit::Ir => print!("{program}"),
        Emit::Wgsl => print!("{}", isoline_gpu::wgsl::generate(program)),
    }
    0
}
