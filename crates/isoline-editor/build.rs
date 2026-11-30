// Embeds the logo as the Windows resource icon of the binary (#192), so
// Explorer, the Start menu and taskbar pins show it. `isoline-cli`'s build
// script is this file too (`include!`d), so both exes get the same icon.
//
// A no-op unless the *target* is Windows: build scripts run on the host, so
// this reads CARGO_CFG_TARGET_OS rather than `cfg!(windows)`.

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let ico = Path::new(&manifest_dir).join("../isoline-editor/assets/isoline.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let ico = ico
        .canonicalize()
        .unwrap_or_else(|e| panic!("{}: {e}", ico.display()));
    // rc.exe resolves a relative ICON path against its working directory, so
    // the script writes the .rc with the icon's absolute path.
    let path = ico.to_str().expect("non-UTF-8 icon path");
    let path = path
        .strip_prefix(r"\\?\")
        .unwrap_or(path)
        .replace('\\', "\\\\");
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    let rc = Path::new(&out_dir).join("icon.rc");
    std::fs::write(&rc, format!("1 ICON \"{path}\"\n")).expect("write icon.rc");
    // `manifest_required` turns a missing or failing resource compiler into
    // a build error instead of a silently icon-less exe.
    if let Err(e) = embed_resource::compile(&rc, embed_resource::NONE).manifest_required() {
        panic!(
            "could not embed the Windows icon: {e}\n\
             Install a resource compiler: the Windows SDK (rc.exe, part of the \
             Visual Studio C++ build tools) for MSVC targets, or windres/llvm-rc \
             for GNU targets."
        );
    }
}
