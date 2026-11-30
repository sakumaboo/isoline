//! Packs square PNGs into a Windows `.ico` with PNG-compressed entries, for the
//! icon embedded in `isoline.exe` and `isoline-editor.exe` (#192). A dev tool,
//! not part of the shipped build; CONTRIBUTING.md has the steps:
//!
//! ```console
//! $ cargo run -p isoline-editor --example pack_ico -- OUT.ico A.png B.png ...
//! ```

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((out, pngs)) = args.split_first().filter(|(_, p)| !p.is_empty()) else {
        eprintln!("usage: pack_ico OUT.ico A.png [B.png ...]");
        return ExitCode::FAILURE;
    };
    let mut images = Vec::new();
    for path in pngs {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{path}: {e}");
                return ExitCode::FAILURE;
            }
        };
        match png_size(&bytes) {
            Some((w, h)) if w == h && (1..=256).contains(&w) => images.push((w, bytes)),
            Some((w, h)) => {
                eprintln!("{path}: {w}x{h}: icon images must be square, at most 256 px");
                return ExitCode::FAILURE;
            }
            None => {
                eprintln!("{path}: not a PNG");
                return ExitCode::FAILURE;
            }
        }
    }
    images.sort_by_key(|(size, _)| *size);
    if let Err(e) = std::fs::write(out, pack(&images)) {
        eprintln!("{out}: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// The width and height from a PNG's IHDR chunk.
fn png_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let be = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    Some((be(16), be(20)))
}

/// An ICONDIR header, one ICONDIRENTRY per image, then the PNGs themselves.
fn pack(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let count = u16::try_from(images.len()).expect("too many images");
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // type: icon
    out.extend_from_slice(&count.to_le_bytes());
    let mut offset = 6 + 16 * images.len();
    for (size, png) in images {
        let dim = if *size == 256 { 0 } else { *size as u8 }; // 0 means 256
        out.extend_from_slice(&[dim, dim, 0, 0]); // width, height, palette, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // colour planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&(png.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += png.len();
    }
    for (_, png) in images {
        out.extend_from_slice(png);
    }
    out
}
