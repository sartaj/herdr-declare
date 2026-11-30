use crate::{Answer, Filter, Item, NewItem, QueueClient};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The log directory: `dirname($ORCH_LOG)` when set (parity runs redirect every log), else
/// `~/Library/Logs/herdr-declare`.
pub fn log_dir() -> PathBuf {
    if let Some(p) = std::env::var("ORCH_LOG").ok().as_deref().and_then(|l| Path::new(l).parent()).filter(|p| !p.as_os_str().is_empty()) {
        return p.to_path_buf();
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    PathBuf::from(home).join("Library/Logs/herdr-declare")
}

/// An item with what happened to it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub item: Item,
    /// `(action, ts)` of the answer.
    pub answer: Option<(String, String)>,
    pub relayed_at: Option<String>,
}

impl Entry {
    pub fn status(&self) -> &'static str {
        match (&self.answer, &self.relayed_at) {
            (None, _) => "open",
            (Some(_), None) => "answered",
            (Some(_), Some(_)) => "relayed",
        }
    }
}

/// File size and mtime, to notice another process appending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stamp(u64, Option<std::time::SystemTime>);

/// An append-only JSONL log. Lines are `{"ts","op":"push","item":{..}}`, `{"ts","op":"answer","id","action"}` and
/// `{"ts","op":"relay","id","target"}`.
pub struct StubQueue {
    path: PathBuf,
}

/// `q7` and `Q7` both mean `Q7`.
pub fn norm_id(id: &str) -> String {
    let id = id.trim();
    match id.strip_prefix('q') {
        Some(rest) if !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) => format!("Q{rest}"),
        _ => id.to_string(),
    }
}

impl StubQueue {
    pub fn new() -> Self {
        Self { path: log_dir().join("queue-stub.jsonl") }
    }
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock_path(&self, suffix: &str) -> PathBuf {
        let mut p = self.path.as_os_str().to_os_string();
        p.push(suffix);
        PathBuf::from(p)
    }

    fn open_lock(&self, suffix: &str) -> Result<File> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let p = self.lock_path(suffix);
        std::fs::OpenOptions::new().create(true).append(true).open(&p).with_context(|| format!("open {}", p.display()))
    }

    /// Blocking exclusive lock around a read-then-append (id allocation, answer validation). Held until dropped.
    fn write_lock(&self) -> Result<File> {
        let f = self.open_lock(".lock")?;
        f.lock().context("lock queue")?;
        Ok(f)
    }

    /// Non-blocking lock that makes one process at a time relay answers. None = another process holds it.
    pub fn relay_lock(&self) -> Result<Option<File>> {
        let f = self.open_lock(".relay.lock")?;
        Ok(f.try_lock().ok().map(|()| f))
    }

    fn append(&self, v: &Value) -> Result<()> {
        if let Some(d) = self.path.parent() {
            std::fs::create_dir_all(d).with_context(|| format!("create {}", d.display()))?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)
            .with_context(|| format!("open {}", self.path.display()))?;
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        f.write_all(line.as_bytes())?; // one write call: appends stay whole across processes
        Ok(())
    }

    fn lines(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    pub fn stamp(&self) -> Stamp {
        match std::fs::metadata(&self.path) {
            Ok(m) => Stamp(m.len(), m.modified().ok()),
            Err(_) => Stamp::default(),
        }
    }

    /// Every item, oldest first, with its answer and relay time.
    pub fn entries(&self) -> Vec<Entry> {
        let mut out: Vec<Entry> = Vec::new();
        for l in self.lines() {
            match l["op"].as_str() {
                Some("push") => {
                    if let Ok(item) = serde_json::from_value::<Item>(l["item"].clone()) {
                        out.push(Entry { item, answer: None, relayed_at: None });
                    }
                }
                Some("answer") => {
                    let id = l["id"].as_str().unwrap_or_default();
                    if let Some(e) = out.iter_mut().find(|e| e.item.id == id && e.answer.is_none()) {
                        e.answer = Some((l["action"].as_str().unwrap_or_default().into(), l["ts"].as_str().unwrap_or_default().into()));
                    }
                }
                Some("relay") => {
                    let id = l["id"].as_str().unwrap_or_default();
                    if let Some(e) = out.iter_mut().find(|e| e.item.id == id) {
                        e.relayed_at = Some(l["ts"].as_str().unwrap_or_default().into());
                    }
                }
                _ => {}
            }
        }
        out
    }

    pub fn get(&self, id: &str) -> Option<Entry> {
        let id = norm_id(id);
        self.entries().into_iter().find(|e| e.item.id == id)
    }

    /// Answered items whose answer has not reached the agent. `fyi` items need no relay.
    pub fn unrelayed(&self) -> Vec<Entry> {
        self.entries().into_iter().filter(|e| e.answer.is_some() && e.relayed_at.is_none() && e.item.kind != "fyi").collect()
    }

    pub fn mark_relayed(&self, id: &str, target: &str) -> Result<()> {
        self.append(&json!({"ts": now(), "op": "relay", "id": id, "target": target}))
    }
}

impl Default for StubQueue {
    fn default() -> Self {
        Self::new()
    }
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

/// Check an answer against the item. Returns the canonical action text.
pub fn check_action(item: &Item, action: &str) -> Result<String> {
    let action = action.trim();
    match action.split_once(':') {
        None if action == "accept" || action == "ignore" => Ok(action.to_string()),
        Some(("choose", n)) => {
            let n: usize = n.trim().parse().map_err(|_| anyhow::anyhow!("choose needs a number, e.g. choose:2"))?;
            if n == 0 || n > item.options.len() {
                bail!("{} has {} option(s); choose:{n} is out of range", item.id, item.options.len());
            }
            Ok(format!("choose:{n}"))
        }
        Some((v @ ("respond" | "edit"), text)) => {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                bail!("{v} needs text, e.g. {v}:go ahead");
            }
            Ok(format!("{v}:{text}"))
        }
        _ => bail!("answer must be accept, ignore, choose:N or respond:TEXT"),
    }
}

impl QueueClient for StubQueue {
    fn push(&self, i: &NewItem) -> Result<String> {
        let _g = self.write_lock()?;
        let n = self
            .lines()
            .iter()
            .filter(|l| l["op"] == "push")
            .filter_map(|l| l["item"]["id"].as_str()?.strip_prefix('Q')?.parse::<u64>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let id = format!("Q{n}");
        let item = Item {
            id: id.clone(),
            kind: i.kind.clone(),
            agent: i.agent.clone(),
            title: i.title.clone(),
            body: i.body.clone(),
            options: i.options.clone(),
            ts: now(),
            priority: if i.priority.is_empty() { "normal".into() } else { i.priority.clone() },
            pane_id: i.pane_id.clone(),
        };
        self.append(&json!({"ts": item.ts, "op": "push", "item": item}))?;
        Ok(id)
    }

    fn list(&self, f: &Filter) -> Result<Vec<Item>> {
        Ok(self
            .entries()
            .into_iter()
            .filter(|e| e.answer.is_none())
            .map(|e| e.item)
            .filter(|i| f.agent.as_ref().is_none_or(|a| &i.agent == a))
            .collect())
    }

    fn answer(&self, id: &str, action: &str) -> Result<()> {
        let _g = self.write_lock()?;
        let id = norm_id(id);
        let Some(e) = self.get(&id) else { bail!("no item {id}") };
        if let Some((a, _)) = &e.answer {
            bail!("{id} is already answered ({a})");
        }
        let action = check_action(&e.item, action)?;
        self.append(&json!({"ts": now(), "op": "answer", "id": id, "action": action}))
    }

    fn answers_since(&self, cursor: Option<&str>) -> Result<Vec<Answer>> {
        let from: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        Ok(self
            .lines()
            .iter()
            .enumerate()
            .filter(|(n, l)| *n >= from && l["op"] == "answer")
            .map(|(n, l)| Answer {
                id: l["id"].as_str().unwrap_or_default().into(),
                action: l["action"].as_str().unwrap_or_default().into(),
                ts: l["ts"].as_str().unwrap_or_default().into(),
                cursor: (n + 1).to_string(),
            })
            .collect())
    }
}
