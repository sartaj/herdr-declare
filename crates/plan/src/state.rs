//! state.json: load, save, lock. Unknown keys are kept at every level (the state is a plain JSON map).
use crate::util::iso;
use serde_json::{json, Map, Value};
use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StateError(pub String);

#[derive(Clone, Debug)]
pub struct State(pub Map<String, Value>);

impl State {
    pub fn section(&self, k: &str) -> Map<String, Value> {
        self.0.get(k).and_then(Value::as_object).cloned().unwrap_or_default()
    }

    /// The object under `k`, created (empty) when absent.
    pub fn section_mut(&mut self, k: &str) -> &mut Map<String, Value> {
        let v = self.0.entry(k.to_string()).or_insert_with(|| json!({}));
        if !v.is_object() {
            *v = json!({});
        }
        v.as_object_mut().expect("object")
    }

    pub fn has_section(&self, k: &str) -> bool {
        self.0.get(k).is_some_and(Value::is_object)
    }

    pub fn agents(&self) -> Map<String, Value> {
        self.section("agents")
    }

    pub fn agent(&self, name: &str) -> Option<&Value> {
        self.0.get("agents").and_then(|a| a.get(name))
    }

    pub fn agent_mut(&mut self, name: &str) -> Option<&mut Value> {
        self.section_mut("agents").get_mut(name)
    }

    pub fn agent_names(&self) -> Vec<String> {
        self.0.get("agents").and_then(Value::as_object).map(|a| a.keys().cloned().collect()).unwrap_or_default()
    }

    pub fn orphans_mut(&mut self) -> &mut Vec<Value> {
        let v = self.0.entry("orphans".to_string()).or_insert_with(|| json!([]));
        if !v.is_array() {
            *v = json!([]);
        }
        v.as_array_mut().expect("array")
    }
}

pub fn new_state(ts: i64) -> State {
    let Value::Object(m) = json!({"version": 1, "adopted_at": iso(ts), "updated_at": iso(ts), "agents": {},
        "orphans": [], "skills": {}, "schedules": {}, "loops": {}, "workspaces": {}})
    else {
        unreachable!()
    };
    State(m)
}

/// The state, or None when there is no file (adopt mode). A file we cannot read is an error: guessing
/// would mean adopting over a record of what to delete.
pub fn load_state(path: &Path) -> Result<Option<State>, StateError> {
    let shown = path.display();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StateError(format!("state file {shown} is unreadable: {e}"))),
    };
    let v: Value = serde_json::from_str(&text)
        .map_err(|e| StateError(format!("state file {shown} is unreadable: {e}")))?;
    let ok = v.get("version").and_then(Value::as_i64) == Some(1) && v.get("agents").is_some_and(Value::is_object);
    let Value::Object(mut m) = v else {
        return Err(StateError(format!("state file {shown} is not a version 1 state file")));
    };
    if !ok {
        return Err(StateError(format!("state file {shown} is not a version 1 state file")));
    }
    for (k, empty) in [
        ("orphans", json!([])),
        ("skills", json!({})),
        ("schedules", json!({})),
        ("loops", json!({})),
        ("workspaces", json!({})),
    ] {
        m.entry(k.to_string()).or_insert(empty);
    }
    Ok(Some(State(m)))
}

/// `json.dump(indent=2)` + newline, to `<path>.tmp<pid>` then rename.
pub fn save_state(path: &Path, st: &mut State, now: i64) -> io::Result<()> {
    st.0.insert("updated_at".into(), Value::String(iso(now)));
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let mut text = serde_json::to_string_pretty(&Value::Object(st.0.clone())).map_err(io::Error::other)?;
    text.push('\n');
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// The apply lock (`<state>.lock`, flock LOCK_EX|LOCK_NB). Ok(None) = held elsewhere; any other failure is an Err.
pub fn lock_apply(state_path: &Path) -> io::Result<Option<File>> {
    if let Some(dir) = state_path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let mut p = state_path.as_os_str().to_os_string();
    p.push(".lock");
    let f = OpenOptions::new().write(true).create(true).truncate(true).open(p)?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(e),
    }
}
