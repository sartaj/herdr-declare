//! Paths and config for one run (approver.Env) plus the append-only logs of the policy crate.
use crate::util::{one_line, py_dumps};
use hd_manifest as hm;
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Env {
    pub root: PathBuf,
    /// dirname(globals.supervise_log): every log lives under it.
    pub log_dir: PathBuf,
    pub state_dir: PathBuf,
    pub log_file: PathBuf,
    pub gap: u64,
    pub notify: String,
    pub ledger_dir: String,
    pub python: String,
    /// `runtime.globals.ledger_script`: absolute path of the ledger CLI; None turns ledger items off.
    pub ledger_script: Option<String>,
    /// `runtime.globals.owner`: who an escalated item is addressed to.
    pub owner: String,
    pub config_path: PathBuf,
}

fn s_of(v: &Value, path: &[&str]) -> Option<String> {
    let mut cur = v;
    for p in path {
        cur = cur.get(*p)?;
    }
    cur.as_str().map(String::from)
}

impl Env {
    pub fn from_config(cfg: &hm::Config) -> Env {
        let sl = s_of(&cfg.raw, &["globals", "supervise_log"]).unwrap_or_default();
        let log_dir = Path::new(&sl).parent().map(Path::to_path_buf).unwrap_or_default();
        let ev = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let state_dir =
            ev("ORCH_APPROVALS_STATE").map(|p| hm::expand_user(&p).into()).unwrap_or_else(|| log_dir.join("approvals-state"));
        let log_file =
            ev("ORCH_APPROVALS_LOG").map(|p| hm::expand_user(&p).into()).unwrap_or_else(|| log_dir.join("approvals.log"));
        Env {
            root: PathBuf::from(s_of(&cfg.raw, &["_repo_root"]).unwrap_or_default()),
            gap: cfg.raw.get("supervisor").and_then(|s| s.get("notify_gap")).and_then(|g| g.as_u64()).unwrap_or(21600),
            notify: s_of(&cfg.raw, &["globals", "notify"]).unwrap_or_default(),
            ledger_dir: s_of(&cfg.raw, &["globals", "ledger_dir"]).unwrap_or_default(),
            python: s_of(&cfg.raw, &["_machine", "python"]).unwrap_or_else(|| "python3".into()),
            ledger_script: s_of(&cfg.raw, &["globals", "ledger_script"]),
            owner: s_of(&cfg.raw, &["globals", "owner"]).unwrap_or_else(|| "owner".into()),
            config_path: PathBuf::from(s_of(&cfg.raw, &["_path"]).unwrap_or_default()),
            log_dir,
            state_dir,
            log_file,
        }
    }

    pub fn policy_dir(&self) -> PathBuf {
        self.log_dir.join("policy")
    }

}

/// Append one line to a file, creating its directory. Errors are swallowed (a log never blocks).
pub fn append_line(path: &Path, line: &str) {
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// approver.log: `<ts> agent=<a> dialog=<t> <decision> reason=<one_line(reason,240)>`; printed, and
/// appended to approvals.log unless dry.
pub fn log_line(env: &Env, agent: &str, dialog: &str, decision: &str, reason: &str, prefix: &str, write: bool, out: &mut dyn FnMut(&str)) {
    let when = hm::now_local();
    let line = format!(
        "{} agent={agent} dialog={dialog} {decision} reason={}",
        when.format("%Y-%m-%d %H:%M:%S"),
        one_line(reason, 240)
    );
    out(&format!("{prefix}{line}"));
    if write {
        append_line(&env.log_file, &line);
    }
}

// ---- per-agent episode state (approvals-state/<agent>.json) -----------------------------------

pub fn state_path(env: &Env, agent: &str) -> PathBuf {
    env.state_dir.join(format!("{agent}.json"))
}

pub fn read_state(env: &Env, agent: &str) -> serde_json::Map<String, Value> {
    std::fs::read_to_string(state_path(env, agent))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| if let Value::Object(m) = v { Some(m) } else { None })
        .unwrap_or_default()
}

pub fn write_state(env: &Env, agent: &str, st: &Value) {
    let _ = std::fs::create_dir_all(&env.state_dir);
    let _ = std::fs::write(state_path(env, agent), py_dumps(st));
}
