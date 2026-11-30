//! The editor's endpoint: a local socket (a named pipe on Windows, a Unix
//! socket elsewhere) that answers one request line per connection through
//! a [`Core`]. Each connection gets its own thread, so a long
//! `events --wait` never holds up the others.

use std::io::{BufRead, BufReader, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use interprocess::local_socket::traits::ListenerExt as _;
use interprocess::local_socket::{ListenerNonblockingMode, ListenerOptions, Stream};

use crate::Core;
use crate::dir::Session;

/// The longest request line read.
const MAX_LINE: u64 = 16 << 20;

/// A listening editor. Dropping it stops listening and removes its session
/// file (and socket).
pub struct Server {
    pub session: Session,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// Listen on `session`'s endpoint, then write its session file.
    pub fn start(session: Session, core: Core) -> std::io::Result<Server> {
        if let Some(d) = session.path.parent() {
            crate::dir::create(d)?;
            #[cfg(unix)]
            crate::dir::create_socket_dir(d, std::path::Path::new(&session.endpoint))?;
        }
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&session.endpoint);
        let listener = ListenerOptions::new()
            .name(crate::client::name(&session.endpoint)?)
            .nonblocking(ListenerNonblockingMode::Neither)
            .create_sync()?;
        session.write()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let thread = std::thread::Builder::new()
            .name("isoline-session".into())
            .spawn(move || {
                for conn in listener.incoming() {
                    if stop2.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let core = core.clone();
                    let _ = std::thread::Builder::new()
                        .name("isoline-session-conn".into())
                        .spawn(move || serve(conn, &core));
                }
            })?;
        Ok(Server {
            session,
            stop,
            thread: Some(thread),
        })
    }
}

impl Server {
    /// The editor opened another file: rewrite the session file.
    pub fn set_file(&mut self, file: Option<&std::path::Path>) -> std::io::Result<()> {
        self.session.file =
            file.map(|f| std::path::absolute(f).unwrap_or_else(|_| f.to_path_buf()));
        self.session.write()
    }
}

/// Answer the one request on `conn`.
fn serve(conn: Stream, core: &Core) {
    use std::io::Read;
    let mut r = BufReader::new(conn);
    let mut line = String::new();
    if (&mut r).take(MAX_LINE).read_line(&mut line).is_err() {
        return;
    }
    let mut out = core.handle(&line);
    out.push('\n');
    let mut conn = r.into_inner();
    let _ = conn.write_all(out.as_bytes());
    let _ = conn.flush();
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.session.path);
        // Wake the accept loop so it sees `stop`.
        let _ = crate::client::connect(&self.session.endpoint);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        #[cfg(not(windows))]
        let _ = std::fs::remove_file(&self.session.endpoint);
    }
}
