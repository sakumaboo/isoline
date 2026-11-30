//! Session files: one per running editor, in a per-user directory only the
//! user can read.
//!
//! - Windows: `%LOCALAPPDATA%\isoline\sessions` (the profile's own ACL);
//! - elsewhere: `$XDG_RUNTIME_DIR/isoline`, else `~/.local/state/isoline/sessions`,
//!   created `0700`, each file `0600`;
//! - `ISOLINE_SESSION_DIR` overrides both (tests, sandboxes).
//!
//! A file is `<pid>.json`: `{"protocol", "pid", "file", "endpoint", "token",
//! "started"}`. The endpoint is a named pipe's name on Windows and a socket
//! path elsewhere.
//!
//! An editor whose external access is off has no session file. It leaves an
//! [`OffMarker`] instead, `<pid>.off` (`{"pid", "file"}`) next to a lock file
//! `<pid>.off.lock` it holds locked, so `isoline session` can say that
//! access is off rather than that no editor runs (#139). The marker has no
//! endpoint and no token: nothing can connect to it. The lock goes with the
//! editor's process, so the marker of an editor that died is found stale and
//! removed.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// Where the session files are.
pub fn dir() -> Result<PathBuf, String> {
    if let Some(d) = std::env::var_os("ISOLINE_SESSION_DIR") {
        return Ok(PathBuf::from(d));
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or("LOCALAPPDATA is not set: there is no per-user directory for sessions")?;
        Ok(PathBuf::from(base).join("isoline").join("sessions"))
    }
    #[cfg(not(windows))]
    {
        if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
            return Ok(PathBuf::from(d).join("isoline"));
        }
        let home = std::env::var_os("HOME").ok_or(
            "neither XDG_RUNTIME_DIR nor HOME is set: there is no per-user directory for sessions",
        )?;
        Ok(PathBuf::from(home).join(".local/state/isoline/sessions"))
    }
}

/// Create the directory, readable by the user only.
pub fn create(d: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(d)?;
        std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(d)
    }
}

/// A running editor, as its session file describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub pid: u32,
    /// The open file (absolute), `None` for an untitled buffer.
    pub file: Option<PathBuf>,
    pub endpoint: String,
    pub token: String,
    pub protocol: u64,
    /// Seconds since the Unix epoch.
    pub started: u64,
    /// The session file itself.
    pub path: PathBuf,
}

impl Session {
    pub fn to_json(&self) -> Value {
        json!({
            "protocol": self.protocol,
            "pid": self.pid,
            "file": self.file.as_ref().map(|f| f.to_string_lossy().into_owned()),
            "endpoint": self.endpoint,
            "token": self.token,
            "started": self.started,
        })
    }

    fn from_json(v: &Value, path: PathBuf) -> Option<Session> {
        Some(Session {
            pid: v.get("pid")?.as_u64()? as u32,
            file: v.get("file").and_then(Value::as_str).map(PathBuf::from),
            endpoint: v.get("endpoint")?.as_str()?.to_string(),
            token: v.get("token")?.as_str()?.to_string(),
            protocol: v.get("protocol").and_then(Value::as_u64).unwrap_or(0),
            started: v.get("started").and_then(Value::as_u64).unwrap_or(0),
            path,
        })
    }

    /// Write the session file (user-only on Unix), replacing one of the
    /// same pid.
    pub fn write(&self) -> std::io::Result<()> {
        if let Some(d) = self.path.parent() {
            create(d)?;
        }
        let tmp = self.path.with_extension("tmp");
        {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            use std::io::Write;
            let mut f = o.open(&tmp)?;
            f.write_all(self.to_json().to_string().as_bytes())?;
        }
        std::fs::rename(&tmp, &self.path)
    }
}

/// A new session for this process in `d`: endpoint and token fresh.
pub fn new_session(d: &Path, file: Option<&Path>) -> Session {
    let pid = std::process::id();
    let token = crate::new_token();
    #[cfg(windows)]
    let endpoint = format!("isoline-{pid}-{}", &token[..8]);
    #[cfg(not(windows))]
    let endpoint = socket_path(d, &format!("{pid}-{}.sock", &token[..8]))
        .to_string_lossy()
        .into_owned();
    Session {
        pid,
        file: file.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf())),
        endpoint,
        token,
        protocol: crate::PROTOCOL,
        started: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        path: d.join(format!("{pid}.json")),
    }
}

/// The longest Unix socket path used, in bytes. `sun_path` holds 104 bytes
/// on macOS and the BSDs and 108 on Linux, including the closing nul.
#[cfg(not(windows))]
const MAX_SOCKET_PATH: usize = 100;

/// Where the socket `name` of a session in `d` goes: in `d` when the path
/// fits in `sun_path`, else (a long `ISOLINE_SESSION_DIR` or `HOME`, or
/// macOS's long temp dirs) in a short directory `/tmp/isoline-<hash of d>`,
/// which [`create_socket_dir`] makes the user's own.
#[cfg(not(windows))]
pub fn socket_path(d: &Path, name: &str) -> PathBuf {
    let p = d.join(name);
    if p.as_os_str().len() <= MAX_SOCKET_PATH {
        return p;
    }
    // FNV-1a: stable across runs and builds, unlike `DefaultHasher`.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in d.as_os_str().as_encoded_bytes() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    PathBuf::from(format!("/tmp/isoline-{:016x}", h)).join(name)
}

/// Make sure the directory of a socket in `sock`, outside the session
/// directory `d`, is the user's alone: created `0700`, or already a real
/// directory (not a link) with the owner of `d` and no access for others.
/// Anything else is an error rather than a socket another user can reach.
#[cfg(unix)]
pub fn create_socket_dir(d: &Path, sock: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let Some(parent) = sock.parent() else {
        return Ok(());
    };
    if parent == d {
        return Ok(());
    }
    match std::fs::DirBuilder::new().mode(0o700).create(parent) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let m = std::fs::symlink_metadata(parent)?;
    let owner = std::fs::metadata(d)?.uid();
    if !m.is_dir() || m.uid() != owner || m.mode() & 0o077 != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a private directory of this user: remove it so the editor can listen",
                parent.display()
            ),
        ));
    }
    Ok(())
}

/// The marker of an editor whose external access is off: written by
/// [`OffMarker::write`], removed when dropped.
pub struct OffMarker {
    path: PathBuf,
    lock_path: PathBuf,
    /// Held locked while the marker stands.
    _lock: std::fs::File,
}

impl OffMarker {
    /// Mark this process's editor of `file` as running with access off.
    pub fn write(d: &Path, file: Option<&Path>) -> std::io::Result<OffMarker> {
        create(d)?;
        let pid = std::process::id();
        let lock_path = d.join(format!("{pid}.off.lock"));
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        lock.try_lock().map_err(std::io::Error::other)?;
        let path = d.join(format!("{pid}.off"));
        let file = file.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf()));
        let body = json!({
            "pid": pid,
            "file": file.as_ref().map(|f| f.to_string_lossy().into_owned()),
        });
        std::fs::write(&path, body.to_string())?;
        Ok(OffMarker {
            path,
            lock_path,
            _lock: lock,
        })
    }
}

impl Drop for OffMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(&self.lock_path);
    }
}

/// The editors in `d` running with external access off: `(pid, file)`,
/// sorted by pid. The markers of editors that died are removed.
pub fn off(d: &Path) -> Vec<(u32, Option<PathBuf>)> {
    let Ok(rd) = std::fs::read_dir(d) else {
        return Vec::new();
    };
    let mut out: Vec<(u32, Option<PathBuf>)> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "off"))
        .filter_map(|p| {
            let lock_path = p.with_extension("off.lock");
            // Locked: the editor holds it. Free (or gone): it died.
            let alive = std::fs::OpenOptions::new()
                .write(true)
                .open(&lock_path)
                .is_ok_and(|f| f.try_lock().is_err());
            if !alive {
                let _ = std::fs::remove_file(&p);
                let _ = std::fs::remove_file(&lock_path);
                return None;
            }
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).ok()?).ok()?;
            Some((
                v.get("pid")?.as_u64()? as u32,
                v.get("file").and_then(Value::as_str).map(PathBuf::from),
            ))
        })
        .collect();
    out.sort_by_key(|(pid, _)| *pid);
    out
}

/// The error for a request that found no session file: no running editor,
/// or (when `off` lists one) an editor with external access off.
pub fn none_error(off: &[(u32, Option<PathBuf>)], spec: Option<&str>) -> String {
    let matching: Vec<&(u32, Option<PathBuf>)> = off
        .iter()
        .filter(|(pid, file)| match spec {
            None => true,
            Some(s) => {
                s.parse::<u32>().is_ok_and(|p| p == *pid)
                    || same_file(file.as_deref(), std::path::absolute(s).ok().as_deref())
                    || file
                        .as_ref()
                        .and_then(|f| f.file_name())
                        .is_some_and(|n| n.to_string_lossy() == s)
            }
        })
        .collect();
    match matching.as_slice() {
        [] => match spec {
            None => "no running editor (start one with `isoline edit FILE`)".into(),
            Some(s) => format!("no running editor has `{s}` open"),
        },
        [(pid, file)] => format!(
            "external access is off in the editor (pid {pid}{}); turn it on in the status bar (click `external: off`)",
            file.as_ref()
                .map(|f| format!(", {}", f.display()))
                .unwrap_or_default()
        ),
        more => format!(
            "external access is off in {} editors; turn it on in the status bar (click `external: off`)",
            more.len()
        ),
    }
}

/// Every session file in `d`, sorted by pid. Unreadable files are skipped.
pub fn read_all(d: &Path) -> Vec<Session> {
    let Ok(rd) = std::fs::read_dir(d) else {
        return Vec::new();
    };
    let mut out: Vec<Session> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| {
            let text = std::fs::read_to_string(&p).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            Session::from_json(&v, p)
        })
        .collect();
    out.sort_by_key(|s| s.pid);
    out
}

/// The editor the last `--live` edit went to (#142): its pid and file. With
/// several editors running, a request that names none goes to the one with
/// this file open.
#[derive(Clone, Debug, PartialEq)]
pub struct LastLive {
    pub pid: u32,
    pub file: Option<PathBuf>,
}

/// The file in `d` that holds [`LastLive`] (not a `.json`, so it is never
/// read as a session).
fn last_live_path(d: &Path) -> PathBuf {
    d.join("last-live.edit")
}

/// Note that a `--live` edit just went to `s`.
pub fn note_live(d: &Path, s: &Session) -> std::io::Result<()> {
    create(d)?;
    let v = json!({
        "pid": s.pid,
        "file": s.file.as_ref().map(|f| f.to_string_lossy().into_owned()),
    });
    std::fs::write(last_live_path(d), v.to_string())
}

/// The editor the last `--live` edit went to, if noted.
pub fn last_live(d: &Path) -> Option<LastLive> {
    let v: Value = serde_json::from_str(&std::fs::read_to_string(last_live_path(d)).ok()?).ok()?;
    Some(LastLive {
        pid: v.get("pid")?.as_u64()? as u32,
        file: v.get("file").and_then(Value::as_str).map(PathBuf::from),
    })
}

/// The session `spec` names among `all`: a pid, or a file (matched by its
/// absolute path, else by its name). `None` picks the only one; with several
/// running, the one that has the file of the last `--live` edit open
/// (`last`; the same editor first when several have it), else it is an
/// error listing each with its `--session` value.
pub fn pick<'a>(
    all: &'a [Session],
    spec: Option<&str>,
    last: Option<&LastLive>,
) -> Result<&'a Session, String> {
    let list = || {
        all.iter()
            .map(|s| {
                format!(
                    "  --session {:<8} {}",
                    s.pid,
                    s.file
                        .as_ref()
                        .map_or("(untitled)".to_string(), |f| f.display().to_string())
                )
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            )
    };
    match spec {
        None => match all {
            [] => Err("no running editor (start one with `isoline edit FILE`)".into()),
            [one] => Ok(one),
            _ => {
                let by_last: Vec<&Session> = last
                    .filter(|l| l.file.is_some())
                    .map(|l| {
                        all.iter()
                            .filter(|s| same_file(s.file.as_deref(), l.file.as_deref()))
                            .collect()
                    })
                    .unwrap_or_default();
                let same_pid = last.and_then(|l| by_last.iter().find(|s| s.pid == l.pid));
                match (by_last.as_slice(), same_pid) {
                    ([one], _) => Ok(one),
                    (_, Some(s)) => Ok(s),
                    _ => Err(format!(
                        "{} editors are running and none has the file of the last --live edit;                          pick one with --session PID|FILE (the `session` argument over MCP):
{}",
                        all.len(),
                        list()
                    )),
                }
            }
        },
        Some(spec) => {
            if let Ok(pid) = spec.parse::<u32>()
                && let Some(s) = all.iter().find(|s| s.pid == pid)
            {
                return Ok(s);
            }
            let abs = std::path::absolute(spec).ok();
            let by_path: Vec<&Session> = all
                .iter()
                .filter(|s| s.file.is_some() && same_file(s.file.as_deref(), abs.as_deref()))
                .collect();
            let by_name: Vec<&Session> = all
                .iter()
                .filter(|s| {
                    s.file
                        .as_ref()
                        .and_then(|f| f.file_name())
                        .is_some_and(|n| n.to_string_lossy() == spec)
                })
                .collect();
            match (by_path.as_slice(), by_name.as_slice()) {
                ([one], _) | ([], [one]) => Ok(one),
                ([], []) => Err(format!(
                    "no running editor has `{spec}` open{}",
                    if all.is_empty() {
                        String::new()
                    } else {
                        format!("; running:\n{}", list())
                    }
                )),
                _ => Err(format!(
                    "several editors match `{spec}`; pick one by pid:\n{}",
                    list()
                )),
            }
        }
    }
}

/// Whether two paths name the same file: equal once canonical (when both
/// exist), else equal as written, ignoring case on Windows.
pub fn same_file(a: Option<&Path>, b: Option<&Path>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return false;
    };
    if let (Ok(x), Ok(y)) = (a.canonicalize(), b.canonicalize()) {
        return x == y;
    }
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("isoline-session-dir-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn fake(d: &Path, pid: u32, file: Option<&str>) -> Session {
        let mut s = new_session(d, file.map(Path::new));
        s.pid = pid;
        s.path = d.join(format!("{pid}.json"));
        s.write().unwrap();
        s
    }

    #[cfg(unix)]
    #[test]
    fn long_session_dirs_put_sockets_somewhere_short() {
        let short = Path::new("/run/user/1000/isoline");
        assert_eq!(socket_path(short, "1-ab.sock"), short.join("1-ab.sock"));
        // Like macOS's temp dir plus a test's own folders.
        let long = Path::new(
            "/var/folders/xy/abcdefghijklmnopqrstuvwxyz012/T/isoline-cli-mcp-12345-session/sessions",
        );
        let p = socket_path(long, "12345-abcdef01.sock");
        assert!(p.as_os_str().len() <= MAX_SOCKET_PATH, "{}", p.display());
        assert!(p.starts_with("/tmp"), "{}", p.display());
        assert_eq!(p, socket_path(long, "12345-abcdef01.sock"));
        assert_ne!(
            p.parent(),
            socket_path(&long.join("other"), "12345-abcdef01.sock").parent()
        );
        // The short directory is made the user's own, and a session can
        // listen there.
        let d = temp(&"long".repeat(30));
        create(&d).unwrap();
        let s = new_session(&d, None);
        assert!(s.endpoint.len() <= MAX_SOCKET_PATH, "{}", s.endpoint);
        create_socket_dir(&d, Path::new(&s.endpoint)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(Path::new(&s.endpoint).parent().unwrap()).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn write_read_and_pick() {
        let d = temp("pick");
        let a = fake(&d, 10, Some("a.isoline"));
        let b = fake(&d, 20, Some("sub/b.isoline"));
        let _u = fake(&d, 30, None);
        let all = read_all(&d);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0], a);
        assert_eq!(pick(&all, Some("20"), None).unwrap().pid, 20);
        assert_eq!(pick(&all, Some("b.isoline"), None).unwrap().pid, 20);
        assert_eq!(pick(&all, Some("a.isoline"), None).unwrap().pid, 10);
        assert_eq!(
            pick(&all, Some(&b.file.clone().unwrap().to_string_lossy()), None)
                .unwrap()
                .pid,
            20
        );
        let e = pick(&all, None, None).unwrap_err();
        assert!(e.contains("3 editors") && e.contains("20"), "{e}");
        assert!(
            pick(&all, Some("c.isoline"), None)
                .unwrap_err()
                .contains("no running editor")
        );
        assert_eq!(pick(&all[..1], None, None).unwrap().pid, 10);
        assert!(
            pick(&[], None, None)
                .unwrap_err()
                .contains("no running editor")
        );
        // Several running: the one with the file of the last live edit.
        assert!(last_live(&d).is_none());
        note_live(&d, &b).unwrap();
        let last = last_live(&d).unwrap();
        assert_eq!(last.pid, 20);
        assert_eq!(pick(&all, None, Some(&last)).unwrap().pid, 20);
        // An explicit --session still wins.
        assert_eq!(pick(&all, Some("10"), Some(&last)).unwrap().pid, 10);
        // The editor restarted on that file: matched by the file.
        let moved = LastLive {
            pid: 99,
            file: last.file.clone(),
        };
        assert_eq!(pick(&all, None, Some(&moved)).unwrap().pid, 20);
        // No editor has it: the error lists the --session values.
        let gone = LastLive {
            pid: 20,
            file: Some(d.join("gone.isoline")),
        };
        let e = pick(&all, None, Some(&gone)).unwrap_err();
        assert!(
            e.contains("--session 10") && e.contains("--session 30"),
            "{e}"
        );
        // The note is not read as a session.
        assert_eq!(read_all(&d).len(), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_editor_with_access_off_leaves_a_marker() {
        let d = temp("off");
        assert!(off(&d).is_empty());
        let m = OffMarker::write(&d, Some(Path::new("a.isoline"))).unwrap();
        // Not a session: nothing to connect to.
        assert!(read_all(&d).is_empty());
        let found = off(&d);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, std::process::id());
        let e = none_error(&found, None);
        assert!(e.contains("external access is off"), "{e}");
        assert!(e.contains("status bar"), "{e}");
        assert!(none_error(&found, Some("a.isoline")).contains("is off"));
        assert!(none_error(&found, Some("b.isoline")).contains("no running editor"));
        assert!(none_error(&[], None).contains("no running editor"));
        drop(m);
        assert!(off(&d).is_empty());
        assert!(
            std::fs::read_dir(&d).unwrap().next().is_none(),
            "both files go"
        );
        // A marker whose lock nobody holds is an editor that died.
        std::fs::write(d.join("7.off"), r#"{"pid": 7, "file": null}"#).unwrap();
        std::fs::write(d.join("7.off.lock"), "").unwrap();
        assert!(off(&d).is_empty());
        assert!(!d.join("7.off").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn files_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let d = temp("private");
        let s = fake(&d, 1, None);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&d), 0o700);
        assert_eq!(mode(&s.path), 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }
}
