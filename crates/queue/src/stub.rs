use crate::{Answer, Filter, Item, NewItem, QueueClient};
use anyhow::{Context, Result};
use serde_json::{json, Value};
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

/// Stand-in for the dash queue API: an append-only JSONL log. Lines are
/// `{"ts","op":"push","item":{..}}` and `{"ts","op":"answer","id","action"}`.
pub struct StubQueue {
    path: PathBuf,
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
}

impl Default for StubQueue {
    fn default() -> Self {
        Self::new()
    }
}

fn now() -> String {
    chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string()
}

impl QueueClient for StubQueue {
    fn push(&self, i: &NewItem) -> Result<String> {
        let n = self.lines().iter().filter(|l| l["op"] == "push").count() + 1;
        let id = format!("q{}-{n}", chrono::Local::now().format("%m%d%H%M%S"));
        let item = Item {
            id: id.clone(),
            kind: i.kind.clone(),
            agent: i.agent.clone(),
            title: i.title.clone(),
            body: i.body.clone(),
            options: i.options.clone(),
            ts: now(),
        };
        self.append(&json!({"ts": item.ts, "op": "push", "item": item}))?;
        Ok(id)
    }

    fn list(&self, f: &Filter) -> Result<Vec<Item>> {
        let lines = self.lines();
        let answered: Vec<&str> = lines.iter().filter(|l| l["op"] == "answer").filter_map(|l| l["id"].as_str()).collect();
        Ok(lines
            .iter()
            .filter(|l| l["op"] == "push")
            .filter_map(|l| serde_json::from_value::<Item>(l["item"].clone()).ok())
            .filter(|i| !answered.contains(&i.id.as_str()))
            .filter(|i| f.agent.as_ref().is_none_or(|a| &i.agent == a))
            .collect())
    }

    fn answer(&self, id: &str, action: &str) -> Result<()> {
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
