//! The CLI's side: find a running editor and send it a request.

use std::io::{BufRead, BufReader, Write};

use interprocess::local_socket::traits::Stream as _;
use interprocess::local_socket::{Name, Stream};
use serde_json::Value;

use crate::Request;
use crate::dir::Session;

/// The socket name of `endpoint`: a named pipe's name on Windows, a socket
/// path elsewhere.
pub fn name(endpoint: &str) -> std::io::Result<Name<'_>> {
    #[cfg(windows)]
    {
        use interprocess::local_socket::{GenericNamespaced, ToNsName};
        endpoint.to_ns_name::<GenericNamespaced>()
    }
    #[cfg(not(windows))]
    {
        use interprocess::local_socket::{GenericFilePath, ToFsName};
        endpoint.to_fs_name::<GenericFilePath>()
    }
}

pub fn connect(endpoint: &str) -> std::io::Result<Stream> {
    Stream::connect(name(endpoint)?)
}

/// Why a request got no answer.
#[derive(Debug)]
pub enum Failed {
    /// The editor is gone (its session file is stale) or not listening.
    Connect(std::io::Error),
    /// The connection broke, or the answer was not JSON.
    Io(String),
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failed::Connect(e) => write!(f, "can't reach the editor: {e}"),
            Failed::Io(e) => write!(f, "the editor did not answer: {e}"),
        }
    }
}

/// Send `req` to `s` and read its response (`{"v", "ok", …}`).
pub fn send(s: &Session, req: &Request) -> Result<Value, Failed> {
    send_raw(&s.endpoint, &req.line(&s.token))
}

/// Send one request line to `endpoint`; the response as JSON.
pub fn send_raw(endpoint: &str, line: &str) -> Result<Value, Failed> {
    let mut conn = connect(endpoint).map_err(Failed::Connect)?;
    conn.write_all(format!("{}\n", line.trim_end()).as_bytes())
        .and_then(|_| conn.flush())
        .map_err(|e| Failed::Io(e.to_string()))?;
    let mut r = BufReader::new(conn);
    let mut out = String::new();
    r.read_line(&mut out)
        .map_err(|e| Failed::Io(e.to_string()))?;
    serde_json::from_str(&out).map_err(|e| Failed::Io(format!("{e}: `{}`", out.trim())))
}

/// The running editors: every session file in `d` whose editor answers;
/// stale files (the editor died) are removed.
pub fn live(d: &std::path::Path) -> Vec<Session> {
    crate::dir::read_all(d)
        .into_iter()
        .filter(|s| {
            let up = connect(&s.endpoint).is_ok();
            if !up {
                let _ = std::fs::remove_file(&s.path);
            }
            up
        })
        .collect()
}
