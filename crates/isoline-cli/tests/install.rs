//! Reinstalling while isoline runs (#157): the install script against a
//! temporary `CARGO_INSTALL_ROOT` holding a copy of `isoline` that runs
//! `isoline mcp`. A stand-in for `cargo` copies a new binary into the bin
//! directory, as `cargo install` would; on Windows that copy alone fails
//! while the old binary runs.
//!
//! Only the copies made here are run and stopped; the binaries in
//! `~/.cargo/bin` are never touched.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

const EXE: &str = std::env::consts::EXE_SUFFIX;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn scratch(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "isoline-install-test-{}-{test}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// An MCP client on a running `isoline mcp`.
struct Mcp {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Mcp {
    fn start(exe: &Path, dir: &Path) -> Mcp {
        let mut child = Command::new(exe)
            .arg("mcp")
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut m = Mcp {
            child,
            stdin,
            stdout,
            next: 0,
        };
        m.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {},
                   "clientInfo": {"name": "install-test", "version": "1.0"}}),
        );
        m.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        m
    }

    fn send(&mut self, msg: &Value) {
        writeln!(self.stdin, "{msg}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "isoline mcp hung up"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v["result"].clone();
            }
        }
    }

    fn nodes(&mut self) -> Value {
        self.request(
            "tools/call",
            json!({"name": "nodes", "arguments": {"target": "fbm"}}),
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        // Only the process this test started, by its handle.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn old_copies(bin: &Path) -> Vec<String> {
    std::fs::read_dir(bin)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with(&format!("isoline{EXE}.old-")))
        .collect()
}

/// The install script, its cargo replaced by `fake` and with `extra`
/// environment.
fn install_script(install_root: &Path, fake: &Path, new: &Path) -> std::process::Output {
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(root().join("scripts/install.ps1"))
        .arg("-Root")
        .arg(install_root)
        .arg("-NoEditor");
        c
    } else {
        let mut c = Command::new("sh");
        c.arg(root().join("scripts/install.sh"))
            .arg("--root")
            .arg(install_root)
            .arg("--no-editor")
            .env("ISOLINE_INSTALL_ASIDE", "1");
        c
    };
    cmd.env("ISOLINE_INSTALL_CARGO", fake)
        .env("ISOLINE_TEST_NEW", new)
        .env_remove("CARGO_INSTALL_ROOT")
        .output()
        .unwrap()
}

/// A stand-in for `cargo install`: copy `$ISOLINE_TEST_NEW` over the
/// installed binary.
fn fake_cargo(dir: &Path) -> PathBuf {
    if cfg!(windows) {
        let p = dir.join("fake-cargo.cmd");
        std::fs::write(
            &p,
            "@copy /y \"%ISOLINE_TEST_NEW%\" \"%CARGO_INSTALL_ROOT%\\bin\\isoline.exe\" >nul\r\n\
             @exit /b %errorlevel%\r\n",
        )
        .unwrap();
        p
    } else {
        let p = dir.join("fake-cargo.sh");
        std::fs::write(
            &p,
            "#!/bin/sh\nexec cp \"$ISOLINE_TEST_NEW\" \"$CARGO_INSTALL_ROOT/bin/isoline\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        p
    }
}

#[test]
fn reinstall_while_mcp_runs() {
    let d = scratch("mcp");
    let install_root = d.join("root");
    let bin = install_root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let built = std::fs::read(env!("CARGO_BIN_EXE_isoline")).unwrap();
    let exe = bin.join(format!("isoline{EXE}"));
    std::fs::write(&exe, &built).unwrap();
    // The "new version": the same program with bytes after it, so its size
    // differs.
    let new = d.join(format!("new-isoline{EXE}"));
    let mut bytes = built.clone();
    bytes.extend_from_slice(b"\0isoline-install-test");
    std::fs::write(&new, &bytes).unwrap();
    let fake = fake_cargo(&d);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&exe, &new] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let mut mcp = Mcp::start(&exe, &d);
    let before = mcp.nodes();
    assert_eq!(before["isError"], false, "{before}");
    assert!(
        before["structuredContent"].get("stale_binary").is_none(),
        "{before}"
    );

    if cfg!(windows) {
        // What the user hit: cargo cannot overwrite the running binary.
        let plain = Command::new(&fake)
            .env("ISOLINE_TEST_NEW", &new)
            .env("CARGO_INSTALL_ROOT", &install_root)
            .output()
            .unwrap();
        assert!(!plain.status.success(), "overwriting a running .exe worked");
    }

    let out = install_script(&install_root, &fake, &new);
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "the install failed:\n{log}");
    assert_eq!(std::fs::read(&exe).unwrap(), bytes, "not replaced:\n{log}");
    let old = old_copies(&bin);
    if cfg!(windows) {
        // Still running, so it could not be deleted yet.
        assert_eq!(old.len(), 1, "{old:?}\n{log}");
        assert!(log.contains("in use"), "{log}");
    }

    // The running server notices.
    std::thread::sleep(std::time::Duration::from_millis(600));
    let after = mcp.nodes();
    assert_eq!(after["isError"], false, "{after}");
    let stale = &after["structuredContent"]["stale_binary"];
    assert!(
        stale["message"]
            .as_str()
            .is_some_and(|m| m.contains("Reconnect")),
        "{after}"
    );
    let texts: Vec<&str> = after["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["text"].as_str())
        .collect();
    assert!(
        texts.iter().any(|t| t.contains("isoline was updated")),
        "{texts:?}"
    );

    // Once it exits, the next isoline to start deletes the old copy.
    drop(mcp);
    let v = Command::new(&exe).arg("--version").output().unwrap();
    assert!(v.status.success());
    assert!(old_copies(&bin).is_empty(), "{:?}", old_copies(&bin));
    let _ = std::fs::remove_dir_all(&d);
}

/// When cargo fails, the old binary is put back.
#[test]
fn a_failed_install_puts_the_old_binary_back() {
    let d = scratch("fail");
    let install_root = d.join("root");
    let bin = install_root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join(format!("isoline{EXE}"));
    std::fs::write(&exe, "old").unwrap();
    // A cargo that fails: its new binary does not exist.
    let fake = fake_cargo(&d);
    let out = install_script(&install_root, &fake, &d.join("missing"));
    assert!(!out.status.success());
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
    assert!(old_copies(&bin).is_empty(), "{:?}", old_copies(&bin));
    let _ = std::fs::remove_dir_all(&d);
}
