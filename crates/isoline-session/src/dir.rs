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
    let endpoint = d
        .join(format!("{pid}-{}.sock", &token[..8]))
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

/// The session `spec` names among `all`: a pid, or a file (matched by its
/// absolute path, else by its name). `None` picks the only one.
pub fn pick<'a>(all: &'a [Session], spec: Option<&str>) -> Result<&'a Session, String> {
    let list = || {
        all.iter()
            .map(|s| {
                format!(
                    "  {}  {}",
                    s.pid,
                    s.file
                        .as_ref()
                        .map_or("(untitled)".to_string(), |f| f.display().to_string())
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    match spec {
        None => match all {
            [] => Err("no running editor (start one with `isoline edit FILE`)".into()),
            [one] => Ok(one),
            _ => Err(format!(
                "{} editors are running; pick one with --session PID|FILE:\n{}",
                all.len(),
                list()
            )),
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

    #[test]
    fn write_read_and_pick() {
        let d = temp("pick");
        let a = fake(&d, 10, Some("a.isoline"));
        let b = fake(&d, 20, Some("sub/b.isoline"));
        let _u = fake(&d, 30, None);
        let all = read_all(&d);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0], a);
        assert_eq!(pick(&all, Some("20")).unwrap().pid, 20);
        assert_eq!(pick(&all, Some("b.isoline")).unwrap().pid, 20);
        assert_eq!(pick(&all, Some("a.isoline")).unwrap().pid, 10);
        assert_eq!(
            pick(&all, Some(&b.file.clone().unwrap().to_string_lossy()))
                .unwrap()
                .pid,
            20
        );
        let e = pick(&all, None).unwrap_err();
        assert!(e.contains("3 editors") && e.contains("20"), "{e}");
        assert!(
            pick(&all, Some("c.isoline"))
                .unwrap_err()
                .contains("no running editor")
        );
        assert_eq!(pick(&all[..1], None).unwrap().pid, 10);
        assert!(pick(&[], None).unwrap_err().contains("no running editor"));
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
