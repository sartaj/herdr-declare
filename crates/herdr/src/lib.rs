//! hd-herdr: typed client for herdr's JSON socket API (protocol 22).
//!
//! The socket takes ONE request per connection (F3), so every `call` opens a fresh connection.
//! Every call has a deadline (default 10 s, see [`Client::with_timeout`]). Subscriptions use
//! their own connection and a std iterator ([`EventStream`]); no async runtime.

mod error;
mod stream;
mod types;

pub use error::{HerdrError, Result};
pub use stream::{Event, EventStream, StreamItem, normalize_kind};
pub use types::*;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

static REQ_SEQ: AtomicU64 = AtomicU64::new(1);

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct Client {
    socket: PathBuf,
    timeout: Duration,
}

/// Resolve herdr's socket: `HERDR_SOCKET_PATH`, else `HERDR_SESSION=<name>` session socket,
/// else `~/.config/herdr/herdr.sock`.
pub fn default_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("HERDR_SOCKET_PATH").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let base = home.join(".config").join("herdr");
    match std::env::var("HERDR_SESSION") {
        Ok(name) if !name.is_empty() => base.join("sessions").join(name).join("herdr.sock"),
        _ => base.join("herdr.sock"),
    }
}

/// Read one `\n` terminated line from `sock`, keeping any extra bytes in `buf`.
fn read_line(sock: &mut UnixStream, buf: &mut Vec<u8>, deadline: Instant, method: &str, total: Duration) -> Result<Vec<u8>> {
    loop {
        if let Some(pos) = buf.iter().position(|b| *b == b'\n') {
            return Ok(buf.drain(..=pos).collect());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(HerdrError::Timeout { method: method.into(), secs: total.as_secs_f64() });
        }
        sock.set_read_timeout(Some(left))?;
        let mut chunk = [0u8; 65536];
        match sock.read(&mut chunk) {
            Ok(0) => return Err(stream::protocol_err(format!("{method}: connection closed before a response"))),
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                return Err(HerdrError::Timeout { method: method.into(), secs: total.as_secs_f64() });
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
}

/// Parse a response line: `{"id","result"}` -> result, `{"id","error"}` -> mapped error.
fn parse_response(line: &[u8], method: &str) -> Result<Value> {
    let mut v: Value = serde_json::from_slice(line)
        .map_err(|e| stream::protocol_err(format!("{method}: bad json response: {e}")))?;
    if let Some(err) = v.get("error") {
        let code = err.get("code").and_then(Value::as_str).unwrap_or("unknown");
        let msg = err.get("message").and_then(Value::as_str).unwrap_or("");
        return Err(HerdrError::from_api(code, msg));
    }
    match v.get_mut("result") {
        Some(r) => Ok(r.take()),
        None => Err(stream::protocol_err(format!("{method}: response has neither result nor error"))),
    }
}

fn field<T: DeserializeOwned>(result: &Value, key: &str, method: &str) -> Result<T> {
    let v = result
        .get(key)
        .ok_or_else(|| stream::protocol_err(format!("{method}: result has no `{key}`")))?;
    serde_json::from_value(v.clone()).map_err(|e| stream::protocol_err(format!("{method}: bad `{key}`: {e}")))
}

fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect::<Map<_, _>>())
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self { socket: default_socket_path(), timeout: DEFAULT_TIMEOUT }
    }

    pub fn with_socket(socket: impl Into<PathBuf>) -> Self {
        Self { socket: socket.into(), timeout: DEFAULT_TIMEOUT }
    }

    /// Per-call deadline covering connect, write and the full response.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket
    }

    fn connect(&self) -> Result<UnixStream> {
        UnixStream::connect(&self.socket).map_err(|e| HerdrError::Connect {
            path: self.socket.display().to_string(),
            source: e,
        })
    }

    fn send(&self, sock: &mut UnixStream, method: &str, params: &Value) -> Result<()> {
        let id = format!("hd-{}", REQ_SEQ.fetch_add(1, Ordering::Relaxed));
        let mut line = serde_json::to_vec(&json!({"id": id, "method": method, "params": params}))
            .map_err(|e| stream::protocol_err(e.to_string()))?;
        line.push(b'\n');
        sock.set_write_timeout(Some(self.timeout))?;
        sock.write_all(&line)?;
        Ok(())
    }

    /// One request on a fresh connection; returns the `result` value.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let deadline = Instant::now() + self.timeout;
        let mut sock = self.connect()?;
        self.send(&mut sock, method, &params)?;
        let mut buf = Vec::new();
        let line = read_line(&mut sock, &mut buf, deadline, method, self.timeout)?;
        parse_response(&line, method)
    }

    fn call_ok(&self, method: &str, params: Value) -> Result<()> {
        self.call(method, params).map(|_| ())
    }

    // ---- agents -----------------------------------------------------------------------

    /// `agent.get`; an unknown target (`agent_not_found`, `pane_not_found`) is `Ok(None)`.
    pub fn agent_get(&self, target: &str) -> Result<Option<AgentInfo>> {
        match self.call("agent.get", json!({"target": target})) {
            Ok(r) => Ok(Some(field(&r, "agent", "agent.get")?)),
            Err(HerdrError::AgentNotFound(_)) | Err(HerdrError::PaneNotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn agent_list(&self) -> Result<Vec<AgentInfo>> {
        let r = self.call("agent.list", json!({}))?;
        field(&r, "agents", "agent.list")
    }

    /// `agent.read` text. `source`: visible | recent | recent_unwrapped | detection.
    pub fn agent_read(&self, target: &str, source: &str, lines: Option<u32>) -> Result<String> {
        let r = self.call("agent.read", json!({"target": target, "source": source, "lines": lines}))?;
        let read: PaneRead = field(&r, "read", "agent.read")?;
        Ok(read.text)
    }

    /// MUTATING: types `text` into the agent and submits it.
    pub fn agent_prompt(&self, target: &str, text: &str) -> Result<()> {
        self.call_ok("agent.prompt", json!({"target": target, "text": text}))
    }

    /// MUTATING: sends key names (e.g. "Enter", "1") to the agent's pane.
    pub fn agent_send_keys(&self, target: &str, keys: &[&str]) -> Result<()> {
        self.call_ok("agent.send_keys", json!({"target": target, "keys": keys}))
    }

    /// MUTATING: gives the agent a name.
    pub fn agent_rename(&self, target: &str, name: &str) -> Result<()> {
        self.call_ok("agent.rename", json!({"target": target, "name": name}))
    }

    // ---- panes ------------------------------------------------------------------------

    pub fn pane_read(&self, pane: &str, source: &str, lines: u32) -> Result<PaneRead> {
        let r = self.call("pane.read", json!({"pane_id": pane, "source": source, "lines": lines}))?;
        field(&r, "read", "pane.read")
    }

    pub fn pane_get(&self, pane: &str) -> Result<Option<PaneInfo>> {
        match self.call("pane.get", json!({"pane_id": pane})) {
            Ok(r) => Ok(Some(field(&r, "pane", "pane.get")?)),
            Err(HerdrError::PaneNotFound(_)) | Err(HerdrError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// MUTATING.
    pub fn pane_send_keys(&self, pane: &str, keys: &[&str]) -> Result<()> {
        self.call_ok("pane.send_keys", json!({"pane_id": pane, "keys": keys}))
    }

    /// MUTATING.
    pub fn pane_report_metadata(&self, p: &MetadataReport) -> Result<()> {
        let params = serde_json::to_value(p).map_err(|e| stream::protocol_err(e.to_string()))?;
        self.call_ok("pane.report_metadata", params)
    }

    /// `pane.list`, optionally limited to one workspace.
    pub fn pane_list(&self, workspace: Option<&str>) -> Result<Vec<PaneInfo>> {
        let r = self.call("pane.list", json!({"workspace_id": workspace}))?;
        field(&r, "panes", "pane.list")
    }

    // ---- workspaces and tabs ----------------------------------------------------------

    pub fn workspace_list(&self) -> Result<Vec<WorkspaceInfo>> {
        let r = self.call("workspace.list", json!({}))?;
        field(&r, "workspaces", "workspace.list")
    }

    pub fn tab_list(&self, workspace: Option<&str>) -> Result<Vec<TabInfo>> {
        let r = self.call("tab.list", json!({"workspace_id": workspace}))?;
        field(&r, "tabs", "tab.list")
    }

    /// MUTATING.
    pub fn tab_close(&self, id: &str) -> Result<()> {
        self.call_ok("tab.close", json!({"tab_id": id}))
    }

    /// MUTATING.
    pub fn workspace_close(&self, id: &str) -> Result<()> {
        self.call_ok("workspace.close", json!({"workspace_id": id}))
    }

    pub fn session_snapshot(&self) -> Result<SessionSnapshot> {
        let r = self.call("session.snapshot", json!({}))?;
        field(&r, "snapshot", "session.snapshot")
    }

    // ---- server / UI ------------------------------------------------------------------

    /// MUTATING (shows a toast).
    pub fn notification_show(&self, title: &str, body: Option<&str>) -> Result<()> {
        self.call_ok("notification.show", obj(vec![("title", json!(title)), ("body", json!(body))]))
    }

    /// MUTATING (reloads herdr's config.toml).
    pub fn reload_config(&self) -> Result<ConfigReload> {
        let r = self.call("server.reload_config", json!({}))?;
        serde_json::from_value(r).map_err(|e| stream::protocol_err(format!("server.reload_config: {e}")))
    }

    /// MUTATING. Returns the raw result (`{"type":"plugin_pane_opened","plugin_pane":{..}}`).
    pub fn plugin_pane_open(&self, p: &PluginPaneOpen) -> Result<Value> {
        let mut params = Map::new();
        params.insert("plugin_id".into(), json!(p.plugin_id));
        params.insert("entrypoint".into(), json!(p.entrypoint));
        for (k, v) in &p.extra {
            params.insert(k.clone(), v.clone());
        }
        self.call("plugin.pane.open", Value::Object(params))
    }

    // ---- events -----------------------------------------------------------------------

    /// Open a subscription on its own connection and wait (up to the call timeout) for
    /// `subscription_started`. A rejected subscription (e.g. `pane_not_found` for a pane that
    /// is gone, F4) is returned as `Err` so the caller can re-snapshot and retry. The stream
    /// ends with `Lost` (events_lost, F5) or `Closed(reason)`: resubscribe, then reconcile from
    /// `session_snapshot()` using `state_change_seq`/`revision` (F6).
    pub fn subscribe(&self, subs: &[Subscription]) -> Result<EventStream> {
        let deadline = Instant::now() + self.timeout;
        let mut sock = self.connect()?;
        let params = json!({"subscriptions": subs});
        self.send(&mut sock, "events.subscribe", &params)?;
        let mut buf = Vec::new();
        let line = read_line(&mut sock, &mut buf, deadline, "events.subscribe", self.timeout)?;
        let result = parse_response(&line, "events.subscribe")?;
        match result.get("type").and_then(Value::as_str) {
            Some("subscription_started") => {}
            other => {
                return Err(stream::protocol_err(format!(
                    "events.subscribe: expected subscription_started, got {other:?}"
                )));
            }
        }
        Ok(EventStream { sock, buf, done: false })
    }
}

/// Run the `herdr` CLI (`herdr pane run` has no socket method). `argv` are the arguments after
/// the binary; if `argv[0]` is itself a path ending in `herdr` it is used as the program.
/// The binary otherwise comes from `HERDR_BIN`, else `herdr` on PATH. Returns `(exit code,
/// stdout+stderr)`; 124 on the 60 s timeout, 127 if it cannot be spawned.
pub fn cli_run(argv: &[&str]) -> (i32, String) {
    let (prog, args): (String, &[&str]) = match argv.first() {
        Some(first) if std::path::Path::new(first).file_name().is_some_and(|n| n == "herdr") => {
            ((*first).to_string(), &argv[1..])
        }
        _ => (std::env::var("HERDR_BIN").unwrap_or_else(|_| "herdr".into()), argv),
    };
    let mut child = match Command::new(&prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (127, format!("{prog}: {e}")),
    };
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let mut b = Vec::new();
            let _ = o.read_to_end(&mut b);
            s = String::from_utf8_lossy(&b).into_owned();
        }
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = err.as_mut() {
            let mut b = Vec::new();
            let _ = o.read_to_end(&mut b);
            s = String::from_utf8_lossy(&b).into_owned();
        }
        s
    });
    let deadline = Instant::now() + Duration::from_secs(60);
    let rc = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break 124;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => break -1,
        }
    };
    let mut text = t_out.join().unwrap_or_default();
    text.push_str(&t_err.join().unwrap_or_default());
    (rc, text)
}
