//! Manifest-level checks and the YAML -> internal dict conversion (orchconf `_manifest_errors`,
//! `_new_key_errors`, `manifest_to_raw`, `validate_manifest`).
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::node::{Key, Node, NodeKind};
use crate::pyfmt::{py_repr, regex_ok, repr_list};
use crate::raw::{
    loop_name_re, validate_raw, AGENT_KEYS, STRATEGIES,
};

pub const DECLARED_DIR: &str = ".herdr-declared";
const MANIFEST_VERSION: i64 = 1;

const MANIFEST_TOP: [&str; 22] = [
    "version", "workspace", "defaults", "agents", "skills", "loops", "schedules", "keepalive", "runtime",
    "subagents", "approval_policies", "worlds", "plugin", "keys", "jobs", "queue", "channels", "brain",
    "plugins", "machines", "intercom", "status",
];
const MANIFEST_DEFAULTS_AGENT: [&str; 3] = ["base", "lead", "state_file"];
const MANIFEST_LOOP_KEYS: [&str; 4] = ["agent", "every", "skill", "enabled"];
const MANIFEST_RULE_KEYS: [&str; 20] = [
    "herdr", "state", "output", "budget_tier", "action", "note", "recheck_output", "recheck_wait", "alert_key",
    "alert_text", "fail_alert_text", "nudge_after", "decided_regex", "decided_lines", "route_text",
    "nudge_text", "min_gap", "unless_state_changed", "prompt_suffix", "cooldown",
];
const MANIFEST_SCHEDULE_KEYS: [&str; 9] =
    ["kind", "target", "prompt", "days", "hours", "skip_status", "enabled", "checkpoint", "windows"];
const MANIFEST_WINDOW_KEYS: [&str; 4] = ["gap", "when", "days", "hours"];
const MANIFEST_RUNTIME_KEYS: [&str; 9] =
    ["globals", "lead_alarm", "watchdog", "ledger", "relay", "rotate", "plans", "front_guard", "repos"];
const MANIFEST_ROLES: [&str; 1] = ["coordinator"];
const LOOP_AGENT_TOOLS: [&str; 3] = ["CronCreate", "CronList", "CronDelete"];
const KEY_ACTIONS: [&str; 6] = ["plan", "apply", "open-world", "queue", "talk", "ask-here"];
const POLICY_MODES: [&str; 3] = ["off", "shadow", "live"];
pub const DEFAULT_EXTRA_TOOLS: [&str; 1] = ["ScheduleWakeup"];

fn manifest_agent_keys() -> Vec<&'static str> {
    let mut v: Vec<&str> = AGENT_KEYS.iter().copied().filter(|k| *k != "name").collect();
    v.extend(["every", "reports_to", "skills", "renamed_from", "merged_from", "subagents", "machine", "start"]);
    v
}

fn job_interval_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[1-9][0-9]*[smhd]$").unwrap())
}

type Map_ = IndexMap<Key, Node>;

fn unknown(wh: &str, d: &Map_, allowed: &[&str]) -> Vec<String> {
    let mut ks: Vec<&Key> = d.keys().filter(|k| !k.as_str().is_some_and(|s| allowed.contains(&s))).collect();
    ks.sort_by_key(|k| k.py_str());
    ks.into_iter().map(|k| format!("{wh}: unknown key {}", k.repr())).collect()
}

fn names_list(v: Option<&Node>) -> bool {
    match v.map(|n| &n.kind) {
        Some(NodeKind::Seq(s)) => s.iter().all(|x| matches!(&x.kind, NodeKind::Str(t) if !t.is_empty())),
        _ => false,
    }
}
fn names_of(v: Option<&Node>) -> Vec<String> {
    if !names_list(v) {
        return Vec::new();
    }
    v.unwrap().as_seq().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}
fn s_nonempty(v: Option<&Node>) -> bool {
    matches!(v.map(|n| &n.kind), Some(NodeKind::Str(s)) if !s.is_empty())
}
fn is_true(v: Option<&Node>) -> bool {
    matches!(v.map(|n| &n.kind), Some(NodeKind::Bool(true)))
}
fn is_bool(v: &Node) -> bool {
    matches!(v.kind, NodeKind::Bool(_))
}
fn str_in(v: Option<&Node>, set: &[&str]) -> bool {
    matches!(v.map(|n| &n.kind), Some(NodeKind::Str(s)) if set.contains(&s.as_str()))
}
fn repr_opt(v: Option<&Node>) -> String {
    v.map(Node::repr).unwrap_or_else(|| "None".into())
}

/// The SKILL.md of a declared skill: at its declared dir, else (until the sources move) at
/// .claude/skills/<name> for the conventional dir.
fn skill_md(root: &Path, name: &str, rel: &str) -> Option<std::path::PathBuf> {
    let mut dirs = vec![root.join(rel)];
    if rel.trim_end_matches('/') == format!("{DECLARED_DIR}/skills/{name}") {
        dirs.push(root.join(".claude").join("skills").join(name));
    }
    dirs.into_iter().map(|d| d.join("SKILL.md")).find(|p| p.is_file())
}

/// A non-empty list of non-empty strings (a command and its arguments).
fn is_cmd_list(n: &Node) -> bool {
    n.as_seq().is_some_and(|s| !s.is_empty() && s.iter().all(|x| matches!(&x.kind, NodeKind::Str(t) if !t.is_empty())))
}

/// `status:` (one status view per repo): milestones file, daily summaries dir, output dir, url, notify command.
fn status_errors(doc: &Node) -> Vec<String> {
    let mut e = Vec::new();
    let Some(m) = doc.get("status").and_then(|q| q.as_map()) else { return e };
    e.extend(unknown("status", m, &["milestones", "daily_dir", "out", "url", "notify", "state_files"]));
    for k in ["milestones", "daily_dir", "out", "url"] {
        if m.get(&Key::s(k)).is_some_and(|v| !s_nonempty(Some(v))) {
            e.push(format!("status: {k} must be a non-empty string"));
        }
    }
    if m.get(&Key::s("notify")).is_some_and(|v| !is_cmd_list(v)) {
        e.push("status: notify must be a non-empty list of strings (command and arguments), not a single string".into());
    }
    if let Some(sf) = m.get(&Key::s("state_files")) {
        match sf.as_map() {
            None => e.push("status: state_files must be a map of agent name to file path".into()),
            Some(sm) => {
                for (k, v) in sm {
                    if !s_nonempty(Some(v)) {
                        e.push(format!("status: state_files {} must be a non-empty path", k.repr()));
                    }
                }
            }
        }
    }
    e
}

fn queue_errors(doc: &Node) -> Vec<String> {
    let mut e = Vec::new();
    let Some(q) = doc.get("queue").and_then(|q| q.as_map()) else { return e };
    e.extend(unknown("queue", q, &["enabled", "path", "tab", "notify", "agent", "on_push"]));
    if let Some(c) = q.get(&Key::s("on_push")) {
        if !is_cmd_list(c) {
            e.push("queue: on_push must be a non-empty list of strings (command and arguments)".into());
        }
    }
    if let Some(a) = q.get(&Key::s("agent")) {
        match a.as_str() {
            Some(name) if !name.is_empty() => {
                let declared = doc.get("agents").and_then(|m| m.as_map()).is_some_and(|m| m.get(&Key::s(name)).is_some());
                if !declared {
                    e.push(format!("queue: agent {name} is not declared under agents"));
                }
            }
            _ => e.push("queue: agent must be the name of a declared agent".into()),
        }
    }
    for k in ["enabled", "notify"] {
        if q.get(&Key::s(k)).is_some_and(|v| !is_bool(v)) {
            e.push(format!("queue: {k} must be true or false"));
        }
    }
    if q.get(&Key::s("path")).is_some_and(|v| !s_nonempty(Some(v))) {
        e.push("queue: path must be a non-empty string".into());
    }
    if let Some(t) = q.get(&Key::s("tab")) {
        match t.as_map() {
            None => e.push("queue: tab must be a map with workspace and name".into()),
            Some(tm) => {
                e.extend(unknown("queue tab", tm, &["workspace", "name"]));
                for k in ["workspace", "name"] {
                    if !s_nonempty(tm.get(&Key::s(k))) {
                        e.push(format!("queue tab: {k} must be a non-empty string"));
                    }
                }
            }
        }
    }
    e
}

/// `intercom:` (agent-to-agent messages): `front` and `liaison` name declared agents, `direct` is a list of sender names.
fn intercom_errors(doc: &Node) -> Vec<String> {
    let mut e = Vec::new();
    let Some(m) = doc.get("intercom").and_then(|q| q.as_map()) else { return e };
    e.extend(unknown("intercom", m, &["enabled", "path", "front", "liaison", "direct", "notify"]));
    let declared = |name: &str| doc.get("agents").and_then(|a| a.as_map()).is_some_and(|a| a.get(&Key::s(name)).is_some());
    for k in ["enabled", "notify"] {
        if m.get(&Key::s(k)).is_some_and(|v| !is_bool(v)) {
            e.push(format!("intercom: {k} must be true or false"));
        }
    }
    if m.get(&Key::s("path")).is_some_and(|v| !s_nonempty(Some(v))) {
        e.push("intercom: path must be a non-empty string".into());
    }
    let list = |k: &str, e: &mut Vec<String>| -> Vec<String> {
        match m.get(&Key::s(k)) {
            None => vec![],
            Some(v) => match v.as_seq() {
                Some(items) if items.iter().all(|i| s_nonempty(Some(i))) => {
                    items.iter().filter_map(|i| i.as_str().map(String::from)).collect()
                }
                _ => {
                    e.push(format!("intercom: {k} must be a list of agent names"));
                    vec![]
                }
            },
        }
    };
    let front = list("front", &mut e);
    let _ = list("direct", &mut e);
    for f in &front {
        if !declared(f) {
            e.push(format!("intercom: front agent {f} is not declared under agents"));
        }
    }
    if let Some(l) = m.get(&Key::s("liaison")) {
        match l.as_str() {
            Some(name) if !name.is_empty() => {
                if !declared(name) {
                    e.push(format!("intercom: liaison {name} is not declared under agents"));
                }
                if front.iter().any(|f| f == name) {
                    e.push(format!("intercom: liaison {name} cannot also be a front agent"));
                }
                if front.is_empty() {
                    e.push("intercom: a liaison needs at least one front agent to stand in for".into());
                }
            }
            _ => e.push("intercom: liaison must be the name of a declared agent".into()),
        }
    }
    e
}

fn start_errors(nn: &str, spec: &Map_) -> Vec<String> {
    let mut e = Vec::new();
    let Some(s) = spec.get(&Key::s("start")) else { return e };
    let Some(sm) = s.as_map() else { return vec![format!("agent {nn}: start must be a map")] };
    e.extend(unknown(&format!("agent {nn} start"), sm, &["kind", "args", "prompt_file", "permission_mode"]));
    for k in ["kind", "prompt_file", "permission_mode"] {
        if sm.get(&Key::s(k)).is_some_and(|v| !s_nonempty(Some(v))) {
            e.push(format!("agent {nn}: start {k} must be a non-empty string"));
        }
    }
    if let Some(a) = sm.get(&Key::s("args")) {
        let ok = a.as_seq().is_some_and(|s| s.iter().all(|x| x.as_str().is_some()));
        if !ok {
            e.push(format!("agent {nn}: start args must be a list of strings"));
        }
    }
    e
}

fn new_key_errors(doc: &Node, root: &Path, agents: &Map_, skills: &Map_) -> Vec<String> {
    let mut e: Vec<String> = Vec::new();
    let empty: Map_ = IndexMap::new();
    let subs_n = doc.get("subagents");
    let pols_n = doc.get("approval_policies");
    for k in ["queue", "channels", "brain", "plugins", "intercom", "status"] {
        if let Some(v) = doc.get(k) {
            if !v.is_map() {
                e.push(format!("{k} must be a map"));
            }
        }
    }
    e.extend(queue_errors(doc));
    e.extend(intercom_errors(doc));
    e.extend(status_errors(doc));
    let mut subs: &Map_ = &empty;
    if let Some(s) = subs_n {
        match s.as_map() {
            None => e.push("subagents must be a map of name to source path (or {source: path})".into()),
            Some(m) => {
                subs = m;
                for (n, rel) in m {
                    let name_ok = n.as_str().is_some_and(|s| loop_name_re().is_match(s));
                    if !name_ok {
                        e.push(format!("subagent {}: name must be letters, digits, . _ -", n.repr()));
                    } else {
                        let src = match &rel.kind {
                            NodeKind::Map(_) => {
                                let m = rel.as_map().unwrap();
                                e.extend(unknown(&format!("subagent {}", n.py_str()), m, &["source"]));
                                m.get(&Key::s("source"))
                            }
                            _ => Some(rel),
                        };
                        match src.and_then(|s| s.as_str()).filter(|r| !r.trim().is_empty()) {
                            None => e.push(format!("subagent {}: source path must be a non-empty string", n.py_str())),
                            Some(r) if !root.join(r).is_file() => e.push(format!("subagent {}: {r} not found", n.py_str())),
                            Some(_) => {}
                        }
                    }
                }
            }
        }
    }
    let mut pols: &Map_ = &empty;
    if let Some(p) = pols_n {
        match p.as_map() {
            None => e.push("approval_policies must be a map".into()),
            Some(m) => {
                pols = m;
                for (p, spec) in m {
                    let pn = p.py_str();
                    let Some(spec) = spec.as_map() else {
                        e.push(format!("approval policy {pn}: must be a map"));
                        continue;
                    };
                    e.extend(unknown(&format!("approval policy {pn}"), spec, &["strategy", "hooks", "screen", "tier0", "tier2"]));
                    if let Some(s) = spec.get(&Key::s("strategy")) {
                        if !matches!(&s.kind, NodeKind::Str(x) if STRATEGIES.contains(&x.as_str())) {
                            e.push(format!("approval policy {pn}: strategy must be one of {}", repr_list(&STRATEGIES)));
                        }
                    }
                    for f in ["hooks", "screen"] {
                        if let Some(v) = spec.get(&Key::s(f)) {
                            // YAML 1.1 reads an unquoted `off` as False, so False counts as "off".
                            let ok = matches!(&v.kind, NodeKind::Str(x) if POLICY_MODES.contains(&x.as_str()))
                                || matches!(v.kind, NodeKind::Bool(false));
                            if !ok {
                                e.push(format!("approval policy {pn}: {f} must be off, shadow or live"));
                            }
                        }
                    }
                    for (tier, allowed) in [("tier0", &["tools", "bash"][..]), ("tier2", &["tools", "bash", "outside_cwd"][..])] {
                        let Some(t) = spec.get(&Key::s(tier)) else { continue };
                        if t.is_null() {
                            continue;
                        }
                        let Some(tm) = t.as_map() else {
                            e.push(format!("approval policy {pn}: {tier} must be a map"));
                            continue;
                        };
                        e.extend(unknown(&format!("approval policy {pn} {tier}"), tm, allowed));
                        if let Some(tools) = tm.get(&Key::s("tools")) {
                            if !names_list(Some(tools)) {
                                e.push(format!("approval policy {pn}: {tier} tools must be a list of names"));
                            }
                        }
                        if let Some(oc) = tm.get(&Key::s("outside_cwd")) {
                            if !is_bool(oc) {
                                e.push(format!("approval policy {pn}: {tier} outside_cwd must be true or false"));
                            }
                        }
                        if let Some(b) = tm.get(&Key::s("bash")) {
                            if !names_list(Some(b)) {
                                e.push(format!("approval policy {pn}: {tier} bash must be a list of regex strings"));
                            } else {
                                for (i, rx) in names_of(Some(b)).iter().enumerate() {
                                    if !regex_ok(rx) {
                                        e.push(format!("approval policy {pn}: {tier} bash pattern {i} is not a valid regex"));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let mut owners: HashMap<String, String> = HashMap::new();
    for (n, spec) in agents {
        let Some(spec) = spec.as_map() else { continue };
        let nn = n.py_str();
        for k in ["renamed_from", "merged_from", "subagents"] {
            if let Some(v) = spec.get(&Key::s(k)) {
                if !names_list(Some(v)) {
                    e.push(format!("agent {nn}: {k} must be a list of names"));
                }
            }
        }
        for o in names_of(spec.get(&Key::s("renamed_from"))) {
            if agents.contains_key(&Key::s(&o)) {
                e.push(format!("agent {nn}: renamed_from {o} is still a declared agent"));
            } else {
                let cur = owners.entry(o.clone()).or_insert_with(|| nn.clone()).clone();
                if cur != nn {
                    e.push(format!("agent {nn}: renamed_from {o} is also claimed by {cur}"));
                }
            }
        }
        for o in names_of(spec.get(&Key::s("merged_from"))) {
            if agents.contains_key(&Key::s(&o)) {
                e.push(format!("agent {nn}: merged_from {o} is still a declared agent"));
            }
        }
        for s in names_of(spec.get(&Key::s("subagents"))) {
            if !subs.contains_key(&Key::s(&s)) {
                e.push(format!("agent {nn}: subagent {s} is not declared under subagents"));
            }
        }
        if let Some(ap) = spec.get(&Key::s("approvals")) {
            if doc.get("approval_policies").is_some()
                && !ap.is_null()
                && !matches!(&ap.kind, NodeKind::Str(s) if s == "all")
                && !pols.contains_key(&Key(ap.clone()))
            {
                e.push(format!("agent {nn}: approvals {} is not declared under approval_policies", ap.py_str()));
            }
        }
    }
    if let Some(worlds) = doc.get("worlds") {
        match worlds.as_map() {
            None => e.push("worlds must be a map".into()),
            Some(wm) => {
                for (w, spec) in wm {
                    let wn = w.py_str();
                    let Some(spec) = spec.as_map() else {
                        e.push(format!("world {wn}: must be a map"));
                        continue;
                    };
                    e.extend(unknown(
                        &format!("world {wn}"),
                        spec,
                        &["cwd", "worktree", "bucket", "skills", "subagents", "brain", "approvals"],
                    ));
                    if !s_nonempty(spec.get(&Key::s("cwd"))) {
                        e.push(format!("world {wn}: cwd must be a non-empty string"));
                    }
                    for k in ["worktree", "bucket"] {
                        if let Some(v) = spec.get(&Key::s(k)) {
                            if !matches!(v.kind, NodeKind::Str(_) | NodeKind::Bool(_)) {
                                e.push(format!("world {wn}: {k} must be a string"));
                            }
                        }
                    }
                    if let Some(b) = spec.get(&Key::s("brain")) {
                        if !is_bool(b) {
                            e.push(format!("world {wn}: brain must be true or false"));
                        }
                    }
                    for (k, known) in [("skills", skills), ("subagents", subs)] {
                        let v = spec.get(&Key::s(k));
                        if v.is_some() && !names_list(v) {
                            e.push(format!("world {wn}: {k} must be a list of names"));
                        } else if let Some(seq) = v.and_then(|n| n.as_seq()) {
                            for x in seq {
                                if !known.contains_key(&Key(x.clone())) {
                                    e.push(format!("world {wn}: {} {} is not declared under {k}", &k[..k.len() - 1], x.py_str()));
                                }
                            }
                        }
                    }
                    if let Some(ap) = spec.get(&Key::s("approvals")) {
                        if !matches!(&ap.kind, NodeKind::Str(s) if s == "all") && !pols.contains_key(&Key(ap.clone())) {
                            e.push(format!("world {wn}: approvals {} is not declared under approval_policies", ap.py_str()));
                        }
                    }
                }
            }
        }
    }
    if let Some(pl) = doc.get("plugin") {
        match pl.as_map() {
            None => e.push("plugin must be a map".into()),
            Some(pm) => {
                e.extend(unknown("plugin", pm, &["id", "min_herdr_version", "path"]));
                for k in ["id", "min_herdr_version", "path"] {
                    if let Some(v) = pm.get(&Key::s(k)) {
                        if !matches!(&v.kind, NodeKind::Str(s) if !s.is_empty()) {
                            e.push(format!("plugin: {k} must be a non-empty string"));
                        }
                    }
                }
            }
        }
    }
    if let Some(ks) = doc.get("keys") {
        match ks.as_map() {
            None => e.push("keys must be a map".into()),
            Some(km) => {
                let mut bound: HashSet<String> = HashSet::new();
                for (a, spec) in km {
                    let an = a.py_str();
                    if !a.as_str().is_some_and(|s| KEY_ACTIONS.contains(&s)) {
                        e.push(format!("keys: unknown action {an}"));
                        continue;
                    }
                    let Some(spec) = spec.as_map() else {
                        e.push(format!("keys {an}: must be a map"));
                        continue;
                    };
                    e.extend(unknown(&format!("keys {an}"), spec, &["key", "description"]));
                    match spec.get(&Key::s("key")).and_then(|k| k.as_str()) {
                        Some(k) if !k.is_empty() => {
                            if !bound.insert(k.to_string()) {
                                e.push(format!("keys: {k} is bound twice"));
                            }
                        }
                        _ => e.push(format!("keys {an}: key must be a non-empty string")),
                    }
                }
            }
        }
    }
    if let Some(jobs) = doc.get("jobs") {
        match jobs.as_map() {
            None => e.push("jobs must be a map".into()),
            Some(jm) => {
                for (j, spec) in jm {
                    let jn = j.py_str();
                    let Some(spec) = spec.as_map() else {
                        e.push(format!("job {jn}: must be a map"));
                        continue;
                    };
                    e.extend(unknown(
                        &format!("job {jn}"),
                        spec,
                        &["runner", "interval", "command", "timeout", "env", "label", "bootstrap_only", "touches"],
                    ));
                    let runner = spec.get(&Key::s("runner"));
                    if !str_in(runner, &["pane", "launchd"]) {
                        e.push(format!("job {jn}: runner must be pane or launchd"));
                    }
                    for k in ["interval", "timeout"] {
                        if let Some(v) = spec.get(&Key::s(k)) {
                            if !matches!(&v.kind, NodeKind::Str(s) if job_interval_re().is_match(s)) {
                                e.push(format!("job {jn}: {k} must look like 60s, 5m or 1h"));
                            }
                        }
                    }
                    let cmd = spec.get(&Key::s("command"));
                    if !names_list(cmd) || !cmd.is_some_and(|c| c.truthy()) {
                        e.push(format!("job {jn}: command must be a non-empty list of strings"));
                    }
                    if let Some(env) = spec.get(&Key::s("env")) {
                        let ok = env.as_map().is_some_and(|m| {
                            m.iter().all(|(k, v)| k.as_str().is_some() && matches!(v.kind, NodeKind::Str(_)))
                        });
                        if !ok {
                            e.push(format!("job {jn}: env must be a map of strings"));
                        }
                    }
                    if let Some(l) = spec.get(&Key::s("label")) {
                        if !matches!(&l.kind, NodeKind::Str(s) if !s.is_empty()) {
                            e.push(format!("job {jn}: label must be a non-empty string"));
                        }
                    }
                    if let Some(b) = spec.get(&Key::s("bootstrap_only")) {
                        if !is_bool(b) {
                            e.push(format!("job {jn}: bootstrap_only must be true or false"));
                        }
                    }
                    if let Some(t) = spec.get(&Key::s("touches")) {
                        let ok = t.as_seq().is_some_and(|s| {
                            s.iter().all(|x| matches!(&x.kind, NodeKind::Str(v) if v == "messages" || v == "drive"))
                        });
                        if !ok {
                            e.push(format!("job {jn}: touches must be a list of messages or drive"));
                        } else if t.truthy() && !str_in(runner, &["pane"]) {
                            e.push(format!("job {jn}: touches messages or drive needs runner: pane"));
                        }
                    }
                }
            }
        }
    }
    e
}

/// Manifest-only checks (shape, strict keys, references, cycles, skill files); every error listed.
pub fn manifest_errors(doc: &Node, root: &Path) -> Vec<String> {
    let mut e: Vec<String> = Vec::new();
    let Some(dm) = doc.as_map() else {
        return vec!["manifest root must be a map".into()];
    };
    {
        let mut ks: Vec<&Key> = dm.keys().filter(|k| !k.as_str().is_some_and(|s| MANIFEST_TOP.contains(&s))).collect();
        ks.sort_by_key(|k| k.py_str());
        for k in ks {
            let note = if k.as_str() == Some("supervisor") { " (renamed: use keepalive)" } else { "" };
            e.push(format!("manifest: unknown key {}{note}", k.repr()));
        }
    }
    let version = doc.get("version");
    let version_ok = match version.map(|n| &n.kind) {
        Some(NodeKind::Int(i)) => *i == MANIFEST_VERSION,
        Some(NodeKind::Float(f)) => *f == MANIFEST_VERSION as f64,
        _ => false,
    };
    if !version_ok {
        e.push(format!("version must be {MANIFEST_VERSION}, got {}", repr_opt(version)));
    }
    if let Some(ws) = doc.get("workspace") {
        if !ws.is_null() {
            match ws.as_map() {
                None => e.push("workspace must be a map".into()),
                Some(wm) => {
                    e.extend(unknown("workspace", wm, &["name"]));
                    if let Some(n) = wm.get(&Key::s("name")) {
                        if !matches!(&n.kind, NodeKind::Str(s) if !s.is_empty()) {
                            e.push("workspace name must be a non-empty string".into());
                        }
                    }
                }
            }
        }
    }
    if let Some(df) = doc.get("defaults") {
        if !df.is_null() {
            match df.as_map() {
                None => e.push("defaults must be a map".into()),
                Some(dfm) => {
                    e.extend(unknown("defaults", dfm, &["launch", "agent"]));
                    if let Some(l) = dfm.get(&Key::s("launch")) {
                        if !l.is_map() {
                            e.push("defaults.launch must be a map".into());
                        }
                    }
                    if let Some(da) = dfm.get(&Key::s("agent")) {
                        if !da.is_null() {
                            match da.as_map() {
                                None => e.push("defaults.agent must be a map".into()),
                                Some(dam) => e.extend(unknown("defaults.agent", dam, &MANIFEST_DEFAULTS_AGENT)),
                            }
                        }
                    }
                }
            }
        }
    }

    let empty: Map_ = IndexMap::new();
    let agents: &Map_ = match doc.get("agents").and_then(|a| a.as_map()) {
        Some(m) if !m.is_empty() => m,
        _ => {
            e.push("agents must be a non-empty map".into());
            &empty
        }
    };
    let skills: &Map_ = match doc.get("skills") {
        None => &empty,
        Some(n) if n.is_null() => &empty,
        Some(n) => match n.as_map() {
            Some(m) => m,
            None => {
                e.push("skills must be a map of name to source dir".into());
                &empty
            }
        },
    };
    for (n, rel) in skills {
        let name_ok = n.as_str().is_some_and(|s| loop_name_re().is_match(s));
        if !name_ok {
            e.push(format!("skill {}: name must be letters, digits, . _ -", n.repr()));
        } else if !matches!(&rel.kind, NodeKind::Str(r) if !r.trim().is_empty()) {
            e.push(format!("skill {}: source dir must be a non-empty string", n.py_str()));
        } else if skill_md(root, n.as_str().unwrap(), rel.as_str().unwrap()).is_none() {
            e.push(format!("skill {}: SKILL.md not found in {}", n.py_str(), rel.as_str().unwrap()));
        }
    }

    e.extend(new_key_errors(doc, root, agents, skills));
    e.extend(crate::vm::vm_errors(doc, agents));

    let mut parents: IndexMap<Key, Option<String>> = IndexMap::new();
    let akeys = manifest_agent_keys();
    for (n, spec) in agents {
        let nn = n.py_str();
        let null_spec = Map_::new();
        let spec_m: &Map_ = if spec.is_null() {
            &null_spec
        } else if let Some(m) = spec.as_map() {
            m
        } else {
            e.push(format!("agent {nn}: must be a map"));
            continue;
        };
        e.extend(unknown(&format!("agent {nn}"), spec_m, &akeys));
        e.extend(start_errors(&nn, spec_m));
        let rt = spec_m.get(&Key::s("reports_to"));
        if let Some(r) = rt {
            if !r.is_null() && r.as_str().is_none() {
                e.push(format!("agent {nn}: reports_to must be an agent name"));
            }
        }
        let rt_str = rt.and_then(|r| r.as_str()).map(|s| s.to_string());
        parents.insert(n.clone(), rt_str.clone());
        let rt_none = rt.is_none_or(|r| r.is_null());
        if let Some(role) = spec_m.get(&Key::s("role")) {
            if !matches!(&role.kind, NodeKind::Str(s) if MANIFEST_ROLES.contains(&s.as_str())) {
                e.push(format!("agent {nn}: role must be {} (or omitted), got {}", py_repr(&Value::String(MANIFEST_ROLES[0].into())), role.repr()));
            } else if rt_none {
                e.push(format!("agent {nn}: role {} needs reports_to", role.repr()));
            }
        }
        if is_true(spec_m.get(&Key::s("builtin"))) {
            if !rt_none {
                e.push(format!("agent {nn}: a built-in agent has no reports_to (it is a root)"));
            }
            if spec_m.contains_key(&Key::s("role")) {
                e.push(format!("agent {nn}: a built-in agent has no role"));
            }
            if let Some(sk) = spec_m.get(&Key::s("skill")).and_then(|s| s.as_str()) {
                if !skills.contains_key(&Key::s(sk)) {
                    e.push(format!("agent {nn}: skill {} is not declared under skills", py_repr(&Value::String(sk.into()))));
                }
            }
        }
        if let Some(sk) = spec_m.get(&Key::s("skills")) {
            if !sk.is_null() {
                let ok = sk.as_seq().is_some_and(|s| s.iter().all(|x| x.as_str().is_some()));
                if !ok {
                    e.push(format!("agent {nn}: skills must be a list of skill names"));
                } else {
                    for x in sk.as_seq().unwrap() {
                        if !skills.contains_key(&Key(x.clone())) {
                            e.push(format!("agent {nn}: skill {} is not declared under skills", x.repr()));
                        }
                    }
                }
            }
        }
    }
    for (n, rt) in &parents {
        let Some(rt) = rt else { continue };
        let nn = n.py_str();
        let rk = Key::s(rt);
        if !agents.contains_key(&rk) {
            e.push(format!("agent {nn}: reports_to {} is not a declared agent", py_repr(&Value::String(rt.clone()))));
        } else if agents.get(&rk).and_then(|a| a.get("builtin")).is_some_and(|b| matches!(b.kind, NodeKind::Bool(true))) {
            e.push(format!(
                "agent {nn}: reports_to {}, a built-in agent (it supervises, it is not a lead)",
                py_repr(&Value::String(rt.clone()))
            ));
        }
    }
    let mut seen_cycles: HashSet<BTreeSet<String>> = HashSet::new();
    for n in parents.keys() {
        let mut path: Vec<Key> = Vec::new();
        let mut cur: Option<Key> = Some(n.clone());
        while let Some(c) = &cur {
            if !parents.contains_key(c) || path.contains(c) {
                break;
            }
            path.push(c.clone());
            cur = parents.get(c).unwrap().as_ref().map(|s| Key::s(s));
        }
        if let Some(c) = &cur {
            if let Some(idx) = path.iter().position(|p| p == c) {
                let cyc: Vec<String> = path[idx..].iter().map(|k| k.py_str()).collect();
                let key: BTreeSet<String> = cyc.iter().cloned().collect();
                if seen_cycles.insert(key) {
                    let mut names = cyc.clone();
                    names.push(cyc[0].clone());
                    e.push(format!("reports_to cycle: {}", names.join(" -> ")));
                }
            }
        }
    }
    if !agents.is_empty() && !parents.values().any(|rt| rt.is_none()) && seen_cycles.is_empty() {
        e.push("no root agent (every agent has reports_to)".into());
    }

    if let Some(loops) = doc.get("loops") {
        if !loops.is_null() {
            match loops.as_map() {
                None => e.push("loops must be a map of loop id to loop".into()),
                Some(lm) => {
                    for (lid, lp) in lm {
                        let ln = lid.py_str();
                        let Some(lpm) = lp.as_map() else {
                            e.push(format!("loop {ln}: must be a map"));
                            continue;
                        };
                        e.extend(unknown(&format!("loop {ln}"), lpm, &MANIFEST_LOOP_KEYS));
                        if let Some(a) = lpm.get(&Key::s("agent")).and_then(|a| a.as_str()) {
                            if !agents.contains_key(&Key::s(a)) {
                                e.push(format!("loop {ln}: agent {} is not a declared agent", py_repr(&Value::String(a.into()))));
                            }
                        }
                        if let Some(s) = lpm.get(&Key::s("skill")).and_then(|a| a.as_str()) {
                            if !skills.contains_key(&Key::s(s)) {
                                e.push(format!("loop {ln}: skill {} is not declared under skills", py_repr(&Value::String(s.into()))));
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(scheds) = doc.get("schedules") {
        if !scheds.is_null() {
            match scheds.as_map() {
                None => e.push("schedules must be a map of schedule id to schedule".into()),
                Some(sm) => {
                    for (sid, s) in sm {
                        let sn = sid.py_str();
                        let Some(s) = s.as_map() else {
                            e.push(format!("schedule {sn}: must be a map"));
                            continue;
                        };
                        e.extend(unknown(&format!("schedule {sn}"), s, &MANIFEST_SCHEDULE_KEYS));
                        if let Some(Node { kind: NodeKind::Seq(ws), .. }) = s.get(&Key::s("windows")) {
                            for (j, w) in ws.iter().enumerate() {
                                if let Some(wm) = w.as_map() {
                                    e.extend(unknown(&format!("schedule {sn} window {j}"), wm, &MANIFEST_WINDOW_KEYS));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if let Some(sup) = doc.get("keepalive") {
        if !sup.is_null() {
            match sup.as_map() {
                None => e.push("keepalive must be a map".into()),
                Some(sm) => {
                    if let Some(rules) = sm.get(&Key::s("rules")) {
                        if !rules.is_null() {
                            match rules.as_map() {
                                Some(rm) if !rm.is_empty() => {
                                    for (rid, r) in rm {
                                        let rn = rid.py_str();
                                        match r.as_map() {
                                            Some(rmm) => e.extend(unknown(&format!("rule {rn}"), rmm, &MANIFEST_RULE_KEYS)),
                                            None => e.push(format!("rule {rn}: must be a map")),
                                        }
                                    }
                                }
                                _ => e.push("keepalive.rules must be a non-empty map of rule id to rule".into()),
                            }
                        }
                    }
                }
            }
        }
    }
    match doc.get("runtime") {
        None => e.push("missing runtime section".into()),
        Some(rt) if rt.is_null() => e.push("missing runtime section".into()),
        Some(rt) => match rt.as_map() {
            None => e.push("runtime must be a map".into()),
            Some(rm) => {
                e.extend(unknown("runtime", rm, &MANIFEST_RUNTIME_KEYS));
                if let Some(repos) = rm.get(&Key::s("repos")) {
                    if !repos.is_null() {
                        match repos.as_map() {
                            None => e.push("runtime.repos must be a map of repo name to settings".into()),
                            Some(rpm) => {
                                for (rn, r) in rpm {
                                    let rnn = rn.py_str();
                                    match r.as_map() {
                                        Some(rmm) => e.extend(unknown(&format!("runtime.repos.{rnn}"), rmm, &["auto_merge"])),
                                        None => e.push(format!("runtime.repos.{rnn}: must be a map")),
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
    }
    e.extend(rename_errors(doc, agents));
    e
}

/// `keepalive coceo_names must include <new> (renamed from <old>)`: a renamed coordinator must stay findable.
fn rename_errors(doc: &Node, agents: &Map_) -> Vec<String> {
    let mut e = Vec::new();
    let names: Vec<String> = doc
        .get("keepalive")
        .and_then(|k| k.get("coceo_names"))
        .and_then(|c| c.as_seq())
        .map(|s| s.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if names.is_empty() {
        return e;
    }
    for (n, spec) in agents {
        let nn = n.py_str();
        let Some(spec) = spec.as_map() else { continue };
        for old in names_of(spec.get(&Key::s("renamed_from"))) {
            if names.contains(&old) && !names.contains(&nn) {
                e.push(format!("keepalive coceo_names must include {nn} (renamed from {old})"));
            }
        }
    }
    e
}

/// A Python value that would make `manifest_to_raw` raise (the caller then reports the other errors only).
struct Raises;

fn truthy_map(n: Option<&Node>) -> Result<Option<&Map_>, Raises> {
    match n {
        None => Ok(None),
        Some(n) if !n.truthy() => Ok(None),
        Some(n) => n.as_map().map(Some).ok_or(Raises),
    }
}

fn to_obj(m: &Map_) -> Map<String, Value> {
    match Node::new(NodeKind::Map(m.clone())).to_value() {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

fn with_id(id: &Key, v: &Node) -> Result<Value, Raises> {
    let vm = match &v.kind {
        NodeKind::Map(m) => m,
        _ => return Err(Raises),
    };
    let mut o = Map::new();
    o.insert("id".into(), Node::new(id.0.kind.clone()).to_value());
    for (k, x) in vm {
        o.insert(k.json_key(), x.to_value());
    }
    Ok(Value::Object(o))
}

fn try_manifest_to_raw(doc: &Node) -> Result<Map<String, Value>, Raises> {
    let dm = doc.as_map().ok_or(Raises)?;
    let df = truthy_map(dm.get(&Key::s("defaults")))?;
    let d_launch = df.and_then(|d| d.get(&Key::s("launch")));
    let d_launch = d_launch.filter(|n| !n.is_null());
    let d_agent = truthy_map(df.and_then(|d| d.get(&Key::s("agent"))))?;
    let dl_map = truthy_map(d_launch)?;
    let default_tools: Vec<Value> = match dl_map.and_then(|m| m.get(&Key::s("extra_tools"))) {
        Some(n) => match &n.kind {
            NodeKind::Seq(s) => s.iter().map(Node::to_value).collect(),
            _ => return Err(Raises),
        },
        None => DEFAULT_EXTRA_TOOLS.iter().map(|s| Value::String(s.to_string())).collect(),
    };
    let loops = truthy_map(dm.get(&Key::s("loops")))?;
    let mut loop_agents: HashSet<String> = HashSet::new();
    if let Some(lm) = loops {
        for lp in lm.values() {
            if let Some(a) = lp.get("agent").and_then(|a| a.as_str()) {
                loop_agents.insert(a.to_string());
            }
        }
    }
    let mut raw = Map::new();
    if let Some(Node { kind: NodeKind::Map(pm), .. }) = dm.get(&Key::s("approval_policies")) {
        let mut o = Map::new();
        for (p, s) in pm {
            let v = if s.is_map() { s.to_value() } else { Value::Object(Map::new()) };
            o.insert(p.json_key(), v);
        }
        raw.insert("_approval_policies".into(), Value::Object(o));
    }
    if let Some(dl) = d_launch {
        raw.insert("launch".into(), dl.to_value());
    }
    let rt = truthy_map(dm.get(&Key::s("runtime")))?;
    if let Some(rt) = rt {
        for sec in ["globals", "lead_alarm", "watchdog", "ledger", "relay", "rotate", "plans", "front_guard"] {
            if let Some(v) = rt.get(&Key::s(sec)) {
                raw.insert(sec.into(), v.to_value());
            }
        }
        if let Some(repos) = rt.get(&Key::s("repos")) {
            let rm = repos.as_map().ok_or(Raises)?;
            let mut out = Vec::new();
            for (n, r) in rm {
                let mut o = Map::new();
                o.insert("name".into(), Node::new(n.0.kind.clone()).to_value());
                if let Some(rr) = truthy_map(Some(r))? {
                    for (k, x) in rr {
                        o.insert(k.json_key(), x.to_value());
                    }
                }
                out.push(Value::Object(o));
            }
            raw.insert("repo".into(), Value::Array(out));
        }
    }
    // the manifest key is keepalive; consumers still read raw["supervisor"]
    let sup_src = truthy_map(dm.get(&Key::s("keepalive")))?;
    let mut sup = sup_src.map(to_obj).unwrap_or_default();
    sup.shift_remove("rules");
    if dm.contains_key(&Key::s("keepalive")) {
        raw.insert("supervisor".into(), Value::Object(sup));
    }
    if let Some(rv) = sup_src.and_then(|m| m.get(&Key::s("rules"))) {
        if !rv.is_null() {
            let rm = rv.as_map().ok_or(Raises)?;
            let mut out = Vec::new();
            for (k, v) in rm {
                out.push(with_id(k, v)?);
            }
            raw.insert("rule".into(), Value::Array(out));
        }
    }
    if let Some(sm) = truthy_map(dm.get(&Key::s("schedules")))? {
        let mut out = Vec::new();
        for (k, v) in sm {
            out.push(with_id(k, v)?);
        }
        raw.insert("schedule".into(), Value::Array(out));
    }
    if let Some(lm) = loops {
        let mut out = Vec::new();
        for (k, v) in lm {
            out.push(with_id(k, v)?);
        }
        raw.insert("loop".into(), Value::Array(out));
    }
    let mut out = Vec::new();
    if let Some(am) = truthy_map(dm.get(&Key::s("agents")))? {
        for (name, spec) in am {
            // an agent with a machine runs in that VM's herdr; the host-side raw dict never sees it
            if spec.get("machine").is_some_and(|m| m.as_str().is_some()) {
                continue;
            }
            let mut spec: Map<String, Value> = if spec.is_null() || !spec.truthy() {
                Map::new()
            } else {
                to_obj(spec.as_map().ok_or(Raises)?)
            };
            let reports_to = spec.shift_remove("reports_to").unwrap_or(Value::Null);
            for k in ["renamed_from", "merged_from", "subagents", "start"] {
                spec.shift_remove(k);
            }
            let skills = spec.shift_remove("skills").unwrap_or(Value::Null);
            let role_in = spec.shift_remove("role").unwrap_or(Value::Null);
            let builtin = spec.get("builtin") == Some(&Value::Bool(true));
            let role: Value = if builtin {
                "builtin".into()
            } else if !crate::pyfmt::truthy(&reports_to) {
                "lead".into()
            } else if crate::pyfmt::truthy(&role_in) {
                role_in
            } else {
                "employee".into()
            };
            let role_s = role.as_str().unwrap_or("").to_string();
            let mut a = Map::new();
            a.insert("name".into(), Node::new(name.0.kind.clone()).to_value());
            a.insert("role".into(), role);
            for (k, v) in spec {
                a.insert(k, v);
            }
            if role_s != "lead" && role_s != "builtin" {
                if let Some(b) = d_agent.and_then(|d| d.get(&Key::s("base"))) {
                    if !a.contains_key("base") {
                        a.insert("base".into(), b.to_value());
                    }
                }
                if !a.contains_key("lead") {
                    let l = d_agent.and_then(|d| d.get(&Key::s("lead"))).map(Node::to_value).unwrap_or(Value::Bool(true));
                    a.insert("lead".into(), l);
                }
                if role_s == "employee" {
                    if let Some(sf) = d_agent.and_then(|d| d.get(&Key::s("state_file"))) {
                        if !a.contains_key("state_file") {
                            a.insert("state_file".into(), sf.to_value());
                        }
                    }
                }
                let mut tools: Vec<Value> = match a.get("extra_tools") {
                    Some(Value::Array(t)) => t.clone(),
                    Some(_) => return Err(Raises),
                    None => default_tools.clone(),
                };
                let mut extra: Vec<Value> = Vec::new();
                if crate::pyfmt::truthy(&skills) {
                    extra.push("Skill".into());
                }
                if name.as_str().is_some_and(|n| loop_agents.contains(n)) {
                    extra.extend(LOOP_AGENT_TOOLS.iter().map(|t| Value::String(t.to_string())));
                }
                for t in extra {
                    if !tools.contains(&t) {
                        tools.push(t);
                    }
                }
                if tools != default_tools || a.contains_key("extra_tools") {
                    a.insert("extra_tools".into(), Value::Array(tools));
                }
            }
            out.push(Value::Object(a));
        }
    }
    raw.insert("agent".into(), Value::Array(out));
    Ok(raw)
}

/// The internal dict (section -> values) every consumer reads. Assumes the manifest checks passed;
/// a shape Python would raise on gives `Null`.
pub fn manifest_to_raw(doc: &Node, _root: &Path) -> Value {
    match try_manifest_to_raw(doc) {
        Ok(m) => Value::Object(m),
        Err(Raises) => Value::Null,
    }
}

fn unknown_agent_key_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^\[\[agent\]\] #\d+ unknown key").unwrap())
}

/// All errors for a manifest doc: manifest-only checks first, then validate_raw on the converted
/// dict. Empty means valid.
pub fn validate_manifest(doc: &Node, root: &Path) -> Vec<String> {
    let mut errs = manifest_errors(doc, root);
    if doc.get("agents").is_some_and(|a| a.is_map()) {
        let Ok(raw) = try_manifest_to_raw(doc) else { return errs };
        // unknown agent keys are already reported (by name) above
        errs.extend(validate_raw(&Value::Object(raw), root, true).into_iter().filter(|x| !unknown_agent_key_re().is_match(x)));
    }
    errs
}

/// Does the doc carry any of the new (Phase 0) keys?
pub fn has_new_keys(doc: &Node) -> bool {
    const TOP: [&str; 13] = [
        "subagents", "approval_policies", "worlds", "plugin", "keys", "jobs", "queue", "channels", "brain", "plugins", "machines",
        "intercom", "status",
    ];
    TOP.iter().any(|k| doc.get(k).is_some())
        || doc.get("agents").and_then(|a| a.as_map()).is_some_and(|m| {
            m.values().any(|s| ["renamed_from", "merged_from", "subagents", "machine", "start"].iter().any(|k| s.get(k).is_some()))
        })
}
