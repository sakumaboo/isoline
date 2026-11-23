//! The session's event log: what changed in the editor, numbered by a
//! change counter, for `isoline session events --since N [--wait SECS]`.
//! Polling, not a stream: a request returns the events after `N` at once,
//! or waits (up to its `wait`) for the next one.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// How many events the log keeps; an older `since` gets `"truncated": true`
/// on the first event it can still see.
pub const KEEP: usize = 1000;

/// One change.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// Its number on the change counter: 1, 2, …
    pub id: u64,
    /// `selection`, `edit`, `mode`, `focus`, `saved`, `reloaded`, `opened`,
    /// `undo`, `redo`, `mark`, `permission`.
    pub kind: String,
    /// Who made it, where it matters: `user`, or an external program: its
    /// `--as` name, else `external`.
    pub actor: Option<String>,
    pub data: Value,
    /// Milliseconds since the Unix epoch.
    pub time: u64,
}

impl Event {
    /// The event as JSON: its data's fields, then `id`, `kind`, `actor` and
    /// `time` (which a field of the same name never hides).
    pub fn to_json(&self) -> Value {
        let mut v = match &self.data {
            Value::Object(_) => self.data.clone(),
            _ => json!({}),
        };
        v["id"] = json!(self.id);
        v["kind"] = json!(self.kind);
        v["time"] = json!(self.time);
        if let Some(a) = &self.actor {
            v["actor"] = json!(a);
        }
        v
    }
}

#[derive(Default)]
struct Log {
    counter: u64,
    events: VecDeque<Event>,
}

/// The log, shared by the editor (which pushes) and the server threads
/// (which wait on it).
#[derive(Default)]
pub struct EventLog {
    log: Mutex<Log>,
    more: Condvar,
}

impl EventLog {
    /// The change counter: the id of the last event (0 before any).
    pub fn counter(&self) -> u64 {
        self.log.lock().unwrap().counter
    }

    /// Record an event; its id.
    pub fn push(&self, kind: &str, actor: Option<&str>, data: Value) -> u64 {
        let mut l = self.log.lock().unwrap();
        l.counter += 1;
        let e = Event {
            id: l.counter,
            kind: kind.to_string(),
            actor: actor.map(str::to_string),
            data,
            time: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        };
        l.events.push_back(e);
        while l.events.len() > KEEP {
            l.events.pop_front();
        }
        drop(l);
        self.more.notify_all();
        self.counter()
    }

    /// The events after `since`, and the counter. With none yet, waits up
    /// to `wait` for one.
    pub fn since(&self, since: u64, wait: Duration) -> (Vec<Event>, u64) {
        let deadline = Instant::now() + wait;
        let mut l = self.log.lock().unwrap();
        while l.counter <= since {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            l = self.more.wait_timeout(l, deadline - now).unwrap().0;
        }
        let mut out: Vec<Event> = l.events.iter().filter(|e| e.id > since).cloned().collect();
        if let Some(first) = out.first_mut()
            && first.id > since + 1
        {
            first.data["truncated"] = json!(true);
        }
        (out, l.counter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn since_returns_later_events_and_waits() {
        let log = Arc::new(EventLog::default());
        assert_eq!(log.since(0, Duration::ZERO), (vec![], 0));
        log.push("mode", Some("user"), json!({"mode": "insert"}));
        log.push("selection", Some("external"), json!({"nodes": ["a"]}));
        let (ev, c) = log.since(1, Duration::ZERO);
        assert_eq!(c, 2);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].to_json()["nodes"][0], "a");
        // A field named like the envelope does not hide it.
        log.push("mark", None, json!({"id": 99, "kind": "x"}));
        let (ev, _) = log.since(2, Duration::ZERO);
        assert_eq!(ev[0].to_json()["id"], 3);
        assert_eq!(ev[0].to_json()["kind"], "mark");
        // A long poll wakes when an event arrives.
        let l2 = log.clone();
        let t = std::thread::spawn(move || l2.since(3, Duration::from_secs(10)));
        std::thread::sleep(Duration::from_millis(50));
        log.push("saved", None, json!({}));
        let (ev, c) = t.join().unwrap();
        assert_eq!((ev.len(), c), (1, 4));
        // And returns empty when it times out.
        let start = Instant::now();
        assert!(log.since(4, Duration::from_millis(60)).0.is_empty());
        assert!(start.elapsed() >= Duration::from_millis(50));
    }

    #[test]
    fn old_events_are_dropped_and_flagged() {
        let log = EventLog::default();
        for _ in 0..KEEP + 5 {
            log.push("edit", Some("user"), json!({}));
        }
        let (ev, c) = log.since(0, Duration::ZERO);
        assert_eq!(ev.len(), KEEP);
        assert_eq!(c, KEEP as u64 + 5);
        assert_eq!(ev[0].data["truncated"], true);
    }
}
