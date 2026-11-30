//! Machine detection, token expansion, load() defaults, repo root resolution.
use chrono::NaiveDateTime;
use serde_json::{Map, Value};
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};

use crate::manifest::{manifest_errors, manifest_to_raw, DECLARED_DIR};
use crate::pyfmt::py_str_repr;
use crate::raw::validate_raw;
use crate::{load_doc, ConfigError};

pub const MANIFEST_NAME: &str = ".herdr-declare.yml";

#[derive(Clone, Debug)]
pub struct Machine {
    pub home: String,
    pub repo_root: String,
    pub python: String,
    pub herdr: String,
    pub drive_root: String,
    pub git_dir: String,
    pub git_slug: String,
    pub user: String,
}

impl Machine {
    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        for (k, v) in [
            ("home", &self.home),
            ("repo_root", &self.repo_root),
            ("python", &self.python),
            ("herdr", &self.herdr),
            ("drive_root", &self.drive_root),
            ("git_dir", &self.git_dir),
            ("git_slug", &self.git_slug),
            ("user", &self.user),
        ] {
            o.insert(k.into(), Value::String(v.clone()));
        }
        Value::Object(o)
    }
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

static ROOT_OVERRIDE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Pin the repo root for this process (`--root`). First call wins.
pub fn set_root(root: PathBuf) {
    let _ = ROOT_OVERRIDE.set(root);
}

/// The nearest ancestor of `from` (itself included) holding `.herdr-declared/.herdr-declare.yml`.
pub fn find_root_from(from: &Path) -> Option<PathBuf> {
    from.ancestors().find(|d| manifest_path(d).is_file()).map(Path::to_path_buf)
}

/// The managed repo: `--root` (set with `set_root`), else `HERDR_DECLARE_ROOT`, else the first directory at or above
/// the cwd that holds `.herdr-declared/.herdr-declare.yml`. The binary lives in its own plugin repo, so its own
/// location says nothing. Hook processes never get here without `set_root`: the rendered command carries `--root`.
pub fn discover_root() -> Option<PathBuf> {
    if let Some(r) = ROOT_OVERRIDE.get() {
        return Some(r.clone());
    }
    if let Some(r) = env("HERDR_DECLARE_ROOT") {
        return Some(PathBuf::from(r));
    }
    find_root_from(&std::env::current_dir().ok()?)
}

/// `discover_root`, or the cwd when there is no repo (commands that need none still run).
pub fn repo_root() -> PathBuf {
    discover_root().or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| PathBuf::from("/"))
}

/// Default manifest path of a repo.
pub fn manifest_path(root: &Path) -> PathBuf {
    root.join(DECLARED_DIR).join(MANIFEST_NAME)
}

/// `path`, else ORCH_CONFIG, else this repo's manifest.
pub fn config_path(path: Option<&Path>) -> PathBuf {
    if let Some(p) = path {
        return p.to_path_buf();
    }
    if let Some(p) = env("ORCH_CONFIG") {
        return PathBuf::from(p);
    }
    manifest_path(&repo_root())
}

fn which(name: &str) -> Option<String> {
    let path = std::env::var("PATH").ok()?;
    for d in path.split(':') {
        let c = Path::new(if d.is_empty() { "." } else { d }).join(name);
        if is_exec(&c) {
            return Some(c.to_string_lossy().into_owned());
        }
    }
    None
}

fn is_exec(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

fn detect_python(home: &str) -> String {
    let cand = Path::new(home).join("homebrew/bin/python3.13");
    if is_exec(&cand) {
        return cand.to_string_lossy().into_owned();
    }
    which("python3.13").unwrap_or_else(|| "python3".into())
}

fn detect_drive(home: &str) -> String {
    // Only the mount dir is listed; nothing inside Drive is touched (that can hang under launchd).
    let dir = Path::new(home).join("Library/CloudStorage");
    let mut hits: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("GoogleDrive-"))
                .collect()
        })
        .unwrap_or_default();
    hits.sort();
    match hits.first() {
        Some(h) => format!("{home}/Library/CloudStorage/{h}/My Drive"),
        None => String::new(),
    }
}

fn user_home() -> String {
    env("HOME").unwrap_or_default()
}

/// Machine config (home, repo root, python, herdr, Drive mount) with the HERDR_DECLARE_* overrides.
pub fn machine() -> Machine {
    let home = env("HERDR_DECLARE_HOME").unwrap_or_else(user_home);
    let repo = repo_root().to_string_lossy().into_owned();
    let git_dir = {
        let t = repo.trim_end_matches('/');
        match t.rfind('/') {
            Some(0) => "/".to_string(),
            Some(i) => t[..i].to_string(),
            None => String::new(),
        }
    };
    let git_slug: String = git_dir.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let user = Path::new(home.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_default();
    Machine {
        python: env("HERDR_DECLARE_PYTHON").unwrap_or_else(|| detect_python(&home)),
        herdr: env("HERDR_DECLARE_HERDR").or_else(|| which("herdr")).unwrap_or_else(|| "herdr".into()),
        drive_root: env("HERDR_DECLARE_DRIVE").unwrap_or_else(|| detect_drive(&home)),
        repo_root: repo,
        git_dir,
        git_slug,
        user,
        home,
    }
}

/// Replace {repo} {home} {drive} {git_dir} {git_slug} in a string (other braces untouched).
pub fn expand_tokens(s: &str, m: &Machine) -> String {
    if !s.contains('{') {
        return s.to_string();
    }
    s.replace("{repo}", &m.repo_root)
        .replace("{home}", &m.home)
        .replace("{drive}", &m.drive_root)
        .replace("{git_dir}", &m.git_dir)
        .replace("{git_slug}", &m.git_slug)
}

fn expand_tree(v: &Value, m: &Machine) -> Value {
    match v {
        Value::String(s) => Value::String(expand_tokens(s, m)),
        Value::Array(a) => Value::Array(a.iter().map(|x| expand_tree(x, m)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), expand_tree(x, m))).collect()),
        o => o.clone(),
    }
}

/// os.path.expanduser for `~` and `~/...`.
pub fn expand_user(p: &str) -> String {
    if p == "~" || p.starts_with("~/") {
        let home = user_home();
        let home = home.trim_end_matches('/');
        return format!("{home}{}", &p[1..]);
    }
    p.to_string()
}

/// os.path.abspath: absolute and lexically normalized.
fn abspath(p: &str) -> String {
    let base = if p.starts_with('/') {
        PathBuf::from(p)
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    normalize(&base).to_string_lossy().into_owned()
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// pathlib `Path.resolve()`: symlinks resolved as far as the path exists.
fn resolve(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
    let abs = normalize(&abs);
    if let Ok(c) = abs.canonicalize() {
        return c;
    }
    let mut tail = Vec::new();
    let mut cur = abs.clone();
    while !cur.exists() {
        match (cur.file_name().map(|n| n.to_os_string()), cur.parent().map(Path::to_path_buf)) {
            (Some(n), Some(par)) => {
                tail.push(n);
                cur = par;
            }
            _ => break,
        }
    }
    let mut base = cur.canonicalize().unwrap_or(cur);
    for t in tail.into_iter().rev() {
        base.push(t);
    }
    base
}

/// The repo root a config file belongs to: the parent of `.herdr-declared/` for the manifest, else two
/// levels above the file's directory.
pub fn repo_root_of(config: &Path) -> PathBuf {
    let p = resolve(config);
    if p.parent().and_then(|d| d.file_name()).is_some_and(|n| n == DECLARED_DIR) {
        return p.ancestors().nth(2).map(Path::to_path_buf).unwrap_or_default();
    }
    p.ancestors().nth(3).map(Path::to_path_buf).unwrap_or_else(|| p.parent().map(Path::to_path_buf).unwrap_or_default())
}

/// `Path(root) / rel` as pathlib writes it (redundant slashes and `.` dropped, absolute rel wins).
fn path_join(root: &str, rel: &str) -> String {
    if rel.starts_with('/') {
        return rel.to_string();
    }
    let mut parts: Vec<&str> = root.split('/').collect();
    parts.extend(rel.split('/'));
    let lead = root.starts_with('/');
    let body: Vec<&str> = parts.into_iter().filter(|s| !s.is_empty() && *s != ".").collect();
    format!("{}{}", if lead { "/" } else { "" }, body.join("/"))
}

/// Naive local datetime, whole seconds. ORCH_NOW overrides (parsed like `datetime.fromisoformat`).
pub fn try_now_local() -> Result<NaiveDateTime, ConfigError> {
    let Ok(s) = std::env::var("ORCH_NOW") else {
        return Ok(chrono::Local::now().naive_local().with_nanosecond_zero());
    };
    if s.is_empty() {
        return Ok(chrono::Local::now().naive_local().with_nanosecond_zero());
    }
    let t = s.trim();
    let bad = || ConfigError(format!("ORCH_NOW is not an ISO datetime: {}", py_str_repr(&s)));
    let has_tz = {
        let time_part = t.split_once(['T', ' ']).map(|x| x.1).unwrap_or("");
        t.ends_with('Z') || time_part.contains('+') || time_part.contains('-')
    };
    let parsed = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(t, f).ok())
        .or_else(|| chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)));
    match parsed {
        Some(d) => Ok(d.with_nanosecond_zero()),
        None if has_tz => Err(ConfigError("ORCH_NOW must be a naive local time (no timezone)".into())),
        None => Err(bad()),
    }
}

trait ZeroNanos {
    fn with_nanosecond_zero(self) -> Self;
}
impl ZeroNanos for NaiveDateTime {
    fn with_nanosecond_zero(self) -> Self {
        use chrono::Timelike;
        self.with_nanosecond(0).unwrap_or(self)
    }
}

/// Like `orchconf.now()`; an invalid ORCH_NOW stops the process with Python's message.
pub fn now_local() -> NaiveDateTime {
    try_now_local().unwrap_or_else(|e| {
        eprintln!("orchconf: {e}");
        std::process::exit(1)
    })
}

/// The loaded configuration: the internal dict with defaults, tokens and env overrides applied.
#[derive(Clone, Debug)]
pub struct Config {
    pub raw: Value,
}

impl Deref for Config {
    type Target = Value;
    fn deref(&self) -> &Value {
        &self.raw
    }
}

fn merged(defaults: Value, over: Option<&Value>) -> Map<String, Value> {
    let mut m = match defaults {
        Value::Object(o) => o,
        _ => Map::new(),
    };
    if let Some(Value::Object(o)) = over {
        for (k, v) in o {
            m.insert(k.clone(), v.clone());
        }
    }
    m
}

fn str_of(v: Option<&Value>) -> String {
    v.and_then(|x| x.as_str()).unwrap_or("").to_string()
}

/// `orchconf.load()`: read, validate, expand tokens and `~`, apply env overrides.
pub fn load(path: Option<&Path>) -> Result<Config, ConfigError> {
    let p = config_path(path);
    let root = repo_root_of(&p);
    let doc = load_doc(&p)?;
    let errs = manifest_errors(&doc, &root);
    if !errs.is_empty() {
        return Err(ConfigError(errs.join("\n")));
    }
    let raw = manifest_to_raw(&doc, &root);
    let errs = validate_raw(&raw, &root, true);
    if !errs.is_empty() {
        return Err(ConfigError(errs.join("\n")));
    }
    let m = machine();
    let Value::Object(mut raw) = expand_tree(&raw, &m) else {
        return Err(ConfigError("config root is not a table".into()));
    };
    raw.insert("_machine".into(), m.to_value());
    let envo = |k: &str| env(k);
    let g = raw.get_mut("globals").and_then(|g| g.as_object_mut()).ok_or_else(|| ConfigError("missing section [globals]".into()))?;
    let cur = |g: &Map<String, Value>, k: &str| str_of(g.get(k));
    let v = expand_user(&envo("ORCH_LOG").unwrap_or_else(|| cur(g, "supervise_log")));
    g.insert("supervise_log".into(), v.into());
    let v = expand_user(&envo("ORCH_STATE_DIR").unwrap_or_else(|| cur(g, "state_dir")));
    g.insert("state_dir".into(), v.into());
    let v = expand_user(&envo("ORCH_NOTIFY").unwrap_or_else(|| cur(g, "notify")));
    g.insert("notify".into(), v.into());
    let repo_root = root.to_string_lossy().into_owned();
    let ledger = if let Some(led) = envo("ORCH_LEDGER_DIR") {
        abspath(&expand_user(&led))
    } else {
        let ld = expand_user(&cur(g, "ledger_dir"));
        if ld.starts_with('/') { ld } else { path_join(&repo_root, &ld) }
    };
    g.insert("ledger_dir".into(), ledger.into());
    // optional scripts: relative paths resolve against the repo root; unset means the feature is off
    let rel = |s: &str| {
        let s = expand_user(s);
        if s.starts_with('/') { s } else { path_join(&root.to_string_lossy(), &s) }
    };
    if let Some(s) = g.get("ledger_script").and_then(|v| v.as_str()).map(rel) {
        g.insert("ledger_script".into(), s.into());
    }
    let emp = envo("ORCH_EMPLOYEES_SH").or_else(|| g.get("employees_script").and_then(|v| v.as_str()).map(String::from));
    if let Some(s) = emp.as_deref().map(rel) {
        g.insert("employees_script".into(), s.into());
    }
    g.entry("owner").or_insert_with(|| "owner".into());
    g.entry("label_prefix").or_insert_with(|| "com.herdr-declare".into());
    let supervise_dir = Path::new(&cur(g, "supervise_log")).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();

    let mut rl = merged(
        serde_json::json!({
            "resend_minutes": 15, "max_sends": 3, "held_alert_minutes": 30, "due": "15m",
            "overdue_text": "Relay to {to} not acknowledged after {n} tries: {title}",
            "held_text": "herdr-declare: relay to {to} held {mins} min (pane {status}): {title}",
            "employees_dir": "{home}/.config/herdr-declare/employees",
        }),
        raw.get("relay"),
    );
    let ed = expand_tokens(&str_of(rl.get("employees_dir")), &m);
    rl.insert("employees_dir".into(), expand_user(&envo("ORCH_EMPLOYEES_DIR").unwrap_or(ed)).into());
    raw.insert("relay".into(), Value::Object(rl));

    let mut ro = merged(
        serde_json::json!({
            "window_tokens": 1000000, "soon_pct": 60, "now_pct": 75, "quiet_user_minutes": 3,
            "quiet_assistant_minutes": 1, "due": "30m", "agent": "coordinator", "owner": "coordinator",
            "transcripts_dir": "{home}/.claude/projects/{git_slug}",
        }),
        raw.get("rotate"),
    );
    let td = expand_tokens(&str_of(ro.get("transcripts_dir")), &m);
    ro.insert("transcripts_dir".into(), expand_user(&envo("ORCH_TRANSCRIPTS_DIR").unwrap_or(td)).into());
    raw.insert("rotate".into(), Value::Object(ro));

    let lc = merged(
        serde_json::json!({"model": "opus", "extra_tools": ["ScheduleWakeup"], "permission_mode": "dontAsk"}),
        raw.get("launch"),
    );
    raw.insert("launch".into(), Value::Object(lc));

    let mut pl = merged(
        serde_json::json!({
            "superior_due_min": 30, "marker_dir": format!("{supervise_dir}/supervise-state"),
            "approve_keys": ["Enter"], "reject_keys": ["Escape"],
        }),
        raw.get("plans"),
    );
    let md = envo("ORCH_PLAN_DIR").unwrap_or_else(|| str_of(pl.get("marker_dir")));
    pl.insert("marker_dir".into(), abspath(&expand_user(&md)).into());
    raw.insert("plans".into(), Value::Object(pl));

    raw.insert("_path".into(), p.to_string_lossy().into_owned().into());
    raw.insert("_repo_root".into(), repo_root.clone().into());
    Ok(Config { raw: Value::Object(raw) })
}
