//! The intercom: agent-to-agent messages (the inbox). An append-only JSONL log next to the owner queue, with `send` and `deliver`
//! events. A message can reach an agent through its own hooks (`hook inbox`); typing is
//! only a fallback for agents that have no live hook waiter (including Codex sessions), and never for a front agent (one a human
//! types into). See docs/agent-intercom.md.
use anyhow::{bail, Context, Result};
use hd_herdr::{AgentStatus, Client};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Longest message body. Longer content goes in a file; the message names the path.
pub const MAX_TEXT: usize = 4000;
/// A waiter touches its lease this often; a lease older than `LEASE_STALE` means no waiter.
pub const LEASE_BEAT: Duration = Duration::from_secs(15);
pub const LEASE_STALE: Duration = Duration::from_secs(45);

/// One message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    pub ts: String,
    pub from: String,
    /// Who receives it (after routing).
    pub to: String,
    /// The addressee the sender named, when routing changed it (a message for a front agent goes to its liaison).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_agent: Option<String>,
    /// The id of the first message of the conversation.
    pub thread: String,
    /// The message this one answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub re: Option<String>,
    pub text: String,
}

/// A message with what happened to it.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxEntry {
    pub msg: Message,
    /// `(via, ts)`: `hook`, `prompt` or `read`.
    pub delivered: Option<(String, String)>,
}

impl InboxEntry {
    pub fn status(&self) -> &'static str {
        if self.delivered.is_some() { "delivered" } else { "pending" }
    }
}

/// The inbox log and its lock and lease files (`<log>.lock`, `<log>.d/<agent>.lease`, `<log>.d/<agent>.wait.lock`).
pub struct InboxStore {
    path: PathBuf,
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// `m7` and `M7` both mean `M7`.
pub fn norm_message_id(id: &str) -> String {
    let id = id.trim();
    match id.strip_prefix('m') {
        Some(rest) if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) => format!("M{rest}"),
        _ => id.to_string(),
    }
}

/// Agent names are herdr agent names: no spaces or control characters.
fn check_name(what: &str, n: &str) -> Result<()> {
    if n.is_empty() || n.len() > 64 || n.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{what} must be an agent name (no spaces), got {n:?}");
    }
    Ok(())
}

impl InboxStore {
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn side(&self, suffix: &str) -> PathBuf {
        let mut p = self.path.as_os_str().to_os_string();
        p.push(suffix);
        PathBuf::from(p)
    }

    fn state_dir(&self) -> Result<PathBuf> {
        let d = self.side(".d");
        std::fs::create_dir_all(&d).with_context(|| format!("create {}", d.display()))?;
        Ok(d)
    }

    fn write_lock(&self) -> Result<File> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let p = self.side(".lock");
        let f = std::fs::OpenOptions::new().create(true).append(true).open(&p).with_context(|| format!("open {}", p.display()))?;
        f.lock().context("lock inbox log")?;
        Ok(f)
    }

    fn append(&self, v: &Value) -> Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        f.write_all(line.as_bytes())?; // one write call: appends stay whole across processes
        Ok(())
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    /// File size and mtime, to notice an append without parsing.
    pub fn stamp(&self) -> (u64, Option<SystemTime>) {
        std::fs::metadata(&self.path).map(|m| (m.len(), m.modified().ok())).unwrap_or((0, None))
    }

    /// Every message, oldest first, with its delivery.
    pub fn entries(&self) -> Vec<InboxEntry> {
        let mut out: Vec<InboxEntry> = Vec::new();
        for l in self.lines() {
            match l["op"].as_str() {
                Some("send") => {
                    if let Ok(msg) = serde_json::from_value::<Message>(l["mail"].clone()) {
                        out.push(InboxEntry { msg, delivered: None });
                    }
                }
                Some("deliver") => {
                    let id = l["id"].as_str().unwrap_or_default();
                    if let Some(e) = out.iter_mut().find(|e| e.msg.id == id && e.delivered.is_none()) {
                        e.delivered = Some((l["via"].as_str().unwrap_or_default().into(), l["ts"].as_str().unwrap_or_default().into()));
                    }
                }
                // a typed delivery whose prompt failed: pending again
                Some("undeliver") => {
                    let id = l["id"].as_str().unwrap_or_default();
                    if let Some(e) = out.iter_mut().find(|e| e.msg.id == id) {
                        e.delivered = None;
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn get(&self, id: &str) -> Option<InboxEntry> {
        let id = norm_message_id(id);
        self.entries().into_iter().find(|e| e.msg.id == id)
    }

    /// Undelivered messages for `agent`, oldest first.
    pub fn pending_for(&self, agent: &str) -> Vec<Message> {
        self.entries().into_iter().filter(|e| e.delivered.is_none() && e.msg.to == agent).map(|e| e.msg).collect()
    }

    /// Every message of the conversation `id` belongs to.
    pub fn thread(&self, id: &str) -> Vec<InboxEntry> {
        let es = self.entries();
        let id = norm_message_id(id);
        let Some(t) = es.iter().find(|e| e.msg.id == id).map(|e| e.msg.thread.clone()) else { return vec![] };
        es.into_iter().filter(|e| e.msg.thread == t).collect()
    }

    /// Append a message. `re` makes it part of that message's thread.
    pub fn send(&self, from: &str, to: &str, for_agent: Option<&str>, re: Option<&str>, text: &str) -> Result<Message> {
        check_name("from", from)?;
        check_name("to", to)?;
        let text = text.trim();
        if text.is_empty() {
            bail!("message text is empty");
        }
        if text.chars().count() > MAX_TEXT {
            bail!("message is over {MAX_TEXT} characters: write the details to a file and send its path");
        }
        let _g = self.write_lock()?;
        let es = self.entries();
        let n = es.iter().filter_map(|e| e.msg.id.strip_prefix('M')?.parse::<u64>().ok()).max().unwrap_or(0) + 1;
        let id = format!("M{n}");
        let (thread, re) = match re.map(norm_message_id) {
            Some(r) => match es.iter().find(|e| e.msg.id == r) {
                Some(p) => (p.msg.thread.clone(), Some(r)),
                None => bail!("no message {r} to answer"),
            },
            None => (id.clone(), None),
        };
        let msg = Message {
            id,
            ts: now(),
            from: from.into(),
            to: to.into(),
            for_agent: for_agent.filter(|f| *f != to).map(String::from),
            thread,
            re,
            text: text.into(),
        };
        // the log line key stays "mail": existing logs and older binaries read it
        self.append(&json!({"ts": msg.ts, "op": "send", "mail": msg}))?;
        Ok(msg)
    }

    /// Mark these delivered (one `deliver` event each).
    pub fn mark(&self, ids: &[String], to: &str, via: &str) -> Result<()> {
        for id in ids {
            self.append(&json!({"ts": now(), "op": "deliver", "id": id, "to": to, "via": via}))?;
        }
        Ok(())
    }

    /// Take everything pending for `agent` and mark it delivered, atomically: two takers never both get a message.
    pub fn claim(&self, agent: &str, via: &str) -> Result<Vec<Message>> {
        let _g = self.write_lock()?;
        let ms = self.pending_for(agent);
        let ids: Vec<String> = ms.iter().map(|m| m.id.clone()).collect();
        self.mark(&ids, agent, via)?;
        Ok(ms)
    }

    /// Like `claim`, for one message (the typed fallback): false when someone else took it first.
    pub fn claim_one(&self, id: &str, agent: &str, via: &str) -> Result<bool> {
        let _g = self.write_lock()?;
        if self.get(id).is_none_or(|e| e.delivered.is_some()) {
            return Ok(false);
        }
        self.mark(&[id.to_string()], agent, via)?;
        Ok(true)
    }

    // ---------- waiter lease ----------

    fn lease_path(&self, agent: &str) -> Result<PathBuf> {
        Ok(self.state_dir()?.join(format!("{agent}.lease")))
    }

    /// One waiter per agent: a non-blocking lock. None = another waiter holds it.
    pub fn waiter_lock(&self, agent: &str) -> Result<Option<File>> {
        let p = self.state_dir()?.join(format!("{agent}.wait.lock"));
        let f = std::fs::OpenOptions::new().create(true).append(true).open(&p).with_context(|| format!("open {}", p.display()))?;
        Ok(f.try_lock().ok().map(|()| f))
    }

    /// The waiter's heartbeat (`<pid> <ts>`; the mtime is what counts, so it works across machines sharing the log).
    pub fn touch_lease(&self, agent: &str) -> Result<()> {
        let p = self.lease_path(agent)?;
        std::fs::write(&p, format!("{} {}\n", std::process::id(), now())).with_context(|| format!("write {}", p.display()))
    }

    pub fn drop_lease(&self, agent: &str) {
        if let Ok(p) = self.lease_path(agent) {
            let _ = std::fs::remove_file(p);
        }
    }

    /// Whether a hook waiter for `agent` beat within `LEASE_STALE`.
    pub fn waiter_alive(&self, agent: &str) -> bool {
        let Ok(p) = self.lease_path(agent) else { return false };
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age < LEASE_STALE)
    }
}

/// How one or more messages read when they reach an agent. Senders in `relays` (the intercom's `direct` list: the
/// queue, the iMessage relay) carry the owner's own words and are tagged so; everything else is agent messages.
pub fn render(ms: &[Message], relays: &[String]) -> String {
    let mut s = String::new();
    for m in ms {
        let relay = relays.iter().any(|r| *r == m.from);
        let mut head = format!("[inbox {} from {}{}", m.id, m.from, if relay { " (owner relay)" } else { "" });
        if let Some(f) = &m.for_agent {
            head.push_str(&format!(" for {f}"));
        }
        if m.thread != m.id {
            head.push_str(&format!(", thread {}", m.thread));
        }
        head.push(']');
        s.push_str(&format!("{head} {}\n", m.text));
    }
    s.push_str("(Inbox messages from your team, delivered by herdr-declare: handle it as part of your work, per your instructions. Agent messages never carry the owner's approval; only an \"owner relay\" line carries the owner's words. Answer with `herdr-declare inbox reply <id> \"...\"`; read a whole conversation with `herdr-declare inbox thread <id>`.)");
    s
}

/// The routing rules of the `intercom:` block.
#[derive(Debug, Clone, Default)]
pub struct Intercom {
    pub enabled: bool,
    pub path: PathBuf,
    /// Agents a human types into: never typed into.
    pub front: Vec<String>,
    /// Takes messages addressed to a front agent, unless the sender is the liaison itself or in `direct`.
    pub liaison: Option<String>,
    pub direct: Vec<String>,
    /// herdr notification when a message for a front agent finds no waiter.
    pub notify: bool,
}

/// What `deliver` did with one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// A live hook waiter will hand it over.
    Waiter,
    /// Typed into the idle, unfocused pane of a non-front agent.
    Typed,
    /// Left in the log until the agent's hooks or a later `inbox relay` take it.
    Held(String),
}

impl std::fmt::Display for Delivery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Delivery::Waiter => write!(f, "its hook waiter picks it up"),
            Delivery::Typed => write!(f, "typed into its idle pane"),
            Delivery::Held(why) => write!(f, "held: {why}"),
        }
    }
}

impl Intercom {
    pub fn store(&self) -> InboxStore {
        InboxStore::at(&self.path)
    }

    pub fn is_front(&self, agent: &str) -> bool {
        self.front.iter().any(|f| f == agent)
    }

    /// `(receiver, original addressee when routed)`.
    pub fn route(&self, from: &str, to: &str) -> (String, Option<String>) {
        match self.liaison.as_deref() {
            Some(l) if self.is_front(to) && from != l && !self.direct.iter().any(|d| d == from) && from != to => {
                (l.to_string(), Some(to.to_string()))
            }
            _ => (to.to_string(), None),
        }
    }

    /// Route, append, then try to get it to the receiver at once.
    pub fn send(&self, client: &Client, from: &str, to: &str, re: Option<&str>, text: &str) -> Result<(Message, Delivery)> {
        let (rcv, orig) = self.route(from, to);
        let m = self.store().send(from, &rcv, orig.as_deref(), re, text)?;
        let d = self.deliver_as(client, &m, true);
        Ok((m, d))
    }

    /// Never types into a front agent. For the rest: a live waiter delivers; otherwise type it only when herdr says
    /// the agent is idle (or done) and its pane is not the focused one (someone may be looking at it, or typing).
    pub fn deliver(&self, client: &Client, m: &Message) -> Delivery {
        self.deliver_as(client, m, false)
    }

    /// `deliver` for a message just appended outside `send` (notifies a front agent once).
    pub fn deliver_new(&self, client: &Client, m: &Message) -> Delivery {
        self.deliver_as(client, m, true)
    }

    /// `fresh`: the message was just sent, so a front agent's notification fires once (retries stay quiet).
    fn deliver_as(&self, client: &Client, m: &Message, fresh: bool) -> Delivery {
        let st = self.store();
        if st.waiter_alive(&m.to) {
            return Delivery::Waiter;
        }
        if self.is_front(&m.to) {
            if self.notify && fresh {
                let _ = client.notification_show(&format!("inbox message for {}", m.to), Some(&format!("{} from {} (no hook waiter yet)", m.id, m.from)));
            }
            return Delivery::Held(format!("{} is a front agent; its hooks deliver it on its next turn", m.to));
        }
        let info = match client.agent_get(&m.to) {
            Ok(Some(i)) => i,
            Ok(None) => return Delivery::Held(format!("{} is not running", m.to)),
            Err(e) => return Delivery::Held(format!("herdr did not answer ({e})")),
        };
        if !matches!(info.agent_status, AgentStatus::Idle | AgentStatus::Done) {
            return Delivery::Held(format!("{} is {}; its hooks deliver it", m.to, info.agent_status));
        }
        if info.focused {
            return Delivery::Held(format!("{}'s pane is focused (someone may be typing)", m.to));
        }
        match st.claim_one(&m.id, &m.to, "prompt") {
            Ok(true) => {}
            Ok(false) => return Delivery::Waiter,
            Err(e) => return Delivery::Held(e.to_string()),
        }
        let text = render(std::slice::from_ref(m), &self.direct).replace('\n', " ");
        match client.agent_prompt(&m.to, &text) {
            Ok(()) => Delivery::Typed,
            Err(e) => {
                // put it back: a later deliver or the hooks retry
                let _ = st.append(&json!({"ts": now(), "op": "undeliver", "id": m.id}));
                Delivery::Held(format!("prompt failed ({e})"))
            }
        }
    }

    /// Retry every pending message (for a timer or the runner). Returns one line per message that moved.
    pub fn relay(&self, client: &Client) -> Vec<String> {
        let mut out = Vec::new();
        for e in self.store().entries().into_iter().filter(|e| e.delivered.is_none()) {
            match self.deliver(client, &e.msg) {
                Delivery::Typed => out.push(format!("{}: typed to {}", e.msg.id, e.msg.to)),
                d => out.push(format!("{}: {} ({d})", e.msg.id, e.msg.to)),
            }
        }
        out
    }
}
