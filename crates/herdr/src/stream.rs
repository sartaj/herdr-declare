//! Event subscription: one dedicated connection that streams `{"event","data"}` lines.

use crate::error::HerdrError;
use crate::types::AgentStatus;
use serde_json::Value;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

/// A decoded event. `kind` is normalised to the dotted subscription name
/// (`pane.agent_status_changed`) whichever spelling the server used. Events carry no id (F6).
#[derive(Debug, Clone)]
pub struct Event {
    pub kind: String,
    pub pane_id: Option<String>,
    pub tab_id: Option<String>,
    pub workspace_id: Option<String>,
    /// Present on `pane.agent_status_changed` (and when a payload carries `agent_status`).
    pub agent_status: Option<AgentStatus>,
    pub agent: Option<String>,
    /// The raw `data` payload.
    pub data: Value,
}

#[derive(Debug, Clone)]
pub enum StreamItem {
    Event(Event),
    /// Server sent error `events_lost` and closed: resubscribe and reconcile from a snapshot.
    Lost,
    /// Connection ended (eof, io error, or a non-events_lost error); the string says why.
    Closed(String),
}

pub struct EventStream {
    pub(crate) sock: UnixStream,
    pub(crate) buf: Vec<u8>,
    pub(crate) done: bool,
}

const KNOWN_PREFIXES: [&str; 6] = ["workspace", "worktree", "tab", "pane", "layout", "agent"];

/// `pane_agent_status_changed` -> `pane.agent_status_changed`; dotted names pass through.
pub fn normalize_kind(kind: &str) -> String {
    if kind.contains('.') {
        return kind.to_string();
    }
    for p in KNOWN_PREFIXES {
        if let Some(rest) = kind.strip_prefix(p).and_then(|r| r.strip_prefix('_')) {
            return format!("{p}.{rest}");
        }
    }
    kind.to_string()
}

fn str_at(v: &Value, path: &[&str]) -> Option<String> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str().map(str::to_string)
}

/// Decode one line. `None` means "not an event, ignore" (acks, unknown shapes).
pub(crate) fn decode_line(line: &[u8]) -> Option<StreamItem> {
    let v: Value = serde_json::from_slice(line).ok()?;
    if let Some(err) = v.get("error") {
        let code = err.get("code").and_then(Value::as_str).unwrap_or("");
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
        return Some(if code == "events_lost" {
            StreamItem::Lost
        } else {
            StreamItem::Closed(format!("{code}: {msg}"))
        });
    }
    // Some servers wrap pushed events in {"id", "result": {...}}; accept both.
    let body = match v.get("result") {
        Some(r) if r.get("event").is_some() => r,
        _ => &v,
    };
    let kind = body.get("event")?.as_str()?;
    let data = body.get("data").cloned().unwrap_or(Value::Null);
    let pane_id = str_at(&data, &["pane_id"]).or_else(|| str_at(&data, &["pane", "pane_id"]));
    let tab_id = str_at(&data, &["tab_id"]).or_else(|| str_at(&data, &["tab", "tab_id"]));
    let workspace_id = str_at(&data, &["workspace_id"]).or_else(|| str_at(&data, &["workspace", "workspace_id"]));
    let agent_status = data
        .get("agent_status")
        .and_then(|s| serde_json::from_value::<AgentStatus>(s.clone()).ok());
    let agent = str_at(&data, &["agent"]);
    Some(StreamItem::Event(Event {
        kind: normalize_kind(kind),
        pane_id,
        tab_id,
        workspace_id,
        agent_status,
        agent,
        data,
    }))
}

impl EventStream {
    /// Wait up to `timeout` for the next item. `None` = nothing arrived (stream still open).
    /// After `Lost` or `Closed` every further call returns `Closed("stream ended")`.
    pub fn next_timeout(&mut self, timeout: Duration) -> Option<StreamItem> {
        if self.done {
            return Some(StreamItem::Closed("stream ended".into()));
        }
        let deadline = Instant::now() + timeout;
        loop {
            while let Some(pos) = self.buf.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buf.drain(..=pos).collect();
                if line.iter().all(u8::is_ascii_whitespace) {
                    continue;
                }
                if let Some(item) = decode_line(&line) {
                    if !matches!(item, StreamItem::Event(_)) {
                        self.done = true;
                    }
                    return Some(item);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            if self.sock.set_read_timeout(Some(left.max(Duration::from_millis(1)))).is_err() {
                self.done = true;
                return Some(StreamItem::Closed("set_read_timeout failed".into()));
            }
            let mut chunk = [0u8; 16384];
            match self.sock.read(&mut chunk) {
                Ok(0) => {
                    self.done = true;
                    return Some(StreamItem::Closed("eof".into()));
                }
                Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    return None;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    self.done = true;
                    return Some(StreamItem::Closed(format!("io error: {e}")));
                }
            }
        }
    }
}

/// Blocking iterator: yields `Event`s, then exactly one `Lost` or `Closed`, then ends.
impl Iterator for EventStream {
    type Item = StreamItem;
    fn next(&mut self) -> Option<StreamItem> {
        if self.done {
            return None;
        }
        loop {
            if let Some(item) = self.next_timeout(Duration::from_secs(3600)) {
                return Some(item);
            }
        }
    }
}

pub(crate) fn protocol_err(msg: impl Into<String>) -> HerdrError {
    HerdrError::Protocol(msg.into())
}
