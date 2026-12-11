//! validate_raw: the checks on the internal dict (port of orchconf.validate_raw and helpers).
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use crate::pyfmt::{formatter_fields, py_repr, regex_ok, repr_list, truthy, value_type_name};

pub type Obj = Map<String, Value>;

/// Repos that may set `auto_merge: true`: a comma list in `HERDR_DECLARE_AUTO_MERGE_REPOS`, empty by default.
pub fn allowed_auto_merge() -> Vec<String> {
    std::env::var("HERDR_DECLARE_AUTO_MERGE_REPOS")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}
pub const DISABLED_ACTIONS: [&str; 4] = ["none", "log", "pause", "stop"];
pub const ACTIONS: [&str; 5] = ["leave", "restart", "rearm", "route_proposal", "alert"];
pub const KINDS: [&str; 2] = ["interval", "slots"];
pub const APPROVALS_VALUES: [&str; 1] = ["all"];
pub const BUILTIN_NAME: &str = "supervisor";
pub const STRATEGIES: [&str; 1] = ["recommended"];
const STATE_FILE_PLACEHOLDERS: [&str; 2] = ["employees_dir", "name"];

const RULE_KEYS: [&str; 21] = [
    "id", "herdr", "state", "output", "budget_tier", "action", "note", "recheck_output", "recheck_wait", "alert_key",
    "alert_text", "fail_alert_text", "nudge_after", "decided_regex", "decided_lines", "route_text",
    "nudge_text", "min_gap", "unless_state_changed", "prompt_suffix", "cooldown",
];
pub const AGENT_KEYS: [&str; 16] = [
    "name", "role", "agent_type", "bucket", "state_file", "supervised", "base", "lead", "enabled", "model",
    "extra_tools", "permission_mode", "approvals", "builtin", "skill", "strategy",
];
// AGENT_KEYS in Python also holds "every"; kept separately so the array length stays obvious.
const AGENT_KEYS_EXTRA: [&str; 1] = ["every"];
/// Optional `runtime.globals` keys. All default to off or generic; see the README, "Configuration".
const GLOBALS_OPTIONAL: [(&str, T); 6] = [
    ("ledger_script", T::Str),
    ("owner", T::Str),
    ("label_prefix", T::Str),
    ("employees_script", T::Str),
    ("merged_into", T::List),
    ("budget_state_file", T::Str),
];
const BUILTIN_KEYS: [&str; 6] = ["builtin", "model", "skill", "strategy", "every", "enabled"];
const LOOP_KEYS: [&str; 5] = ["id", "agent", "every", "skill", "enabled"];
const SUPERVISOR_SCHEMA: [&str; 5] = ["notify_gap", "resume_prompt", "coceo_names", "coceo_regex", "login_tail_lines"];
const SUPERVISOR_OPTIONAL: [&str; 4] =
    ["rearm_owns_idle", "disabled_action", "disabled_stop_grace_min", "disabled_pause_prompt"];

#[derive(Clone, Copy, PartialEq)]
enum T {
    Int,
    Str,
    List,
}

const SCHEMA: [(&str, &[(&str, T)]); 4] = [
    (
        "globals",
        &[
            ("supervise_log", T::Str),
            ("state_dir", T::Str),
            ("notify", T::Str),
            ("quiet_hours", T::List),
            ("ledger_dir", T::Str),
        ],
    ),
    (
        "lead_alarm",
        &[
            ("agent", T::Str),
            ("ticks", T::Int),
            ("repeat_minutes", T::Int),
            ("text", T::Str),
            ("cleared_text", T::Str),
        ],
    ),
    (
        "watchdog",
        &[
            ("stale_minutes", T::Int),
            ("repeat_minutes", T::Int),
            ("text", T::Str),
            ("wake_gap_minutes", T::Int),
            ("wake_text", T::Str),
        ],
    ),
    ("ledger", &[("overdue_repeat_minutes", T::Int), ("text", T::Str)]),
];

const PLACEHOLDERS: [(&str, &str, &[&str]); 5] = [
    ("lead_alarm", "text", &["mins", "since"]),
    ("lead_alarm", "cleared_text", &["mins"]),
    ("watchdog", "text", &["mins", "last"]),
    ("watchdog", "wake_text", &["from", "to"]),
    ("ledger", "text", &["owner", "to", "title", "due", "id"]),
];

const RELAY_SCHEMA: [(&str, T); 7] = [
    ("resend_minutes", T::Int),
    ("max_sends", T::Int),
    ("held_alert_minutes", T::Int),
    ("due", T::Str),
    ("overdue_text", T::Str),
    ("held_text", T::Str),
    ("employees_dir", T::Str),
];
const RELAY_PLACEHOLDERS: [(&str, &[&str]); 2] = [
    ("overdue_text", &["owner", "to", "title", "id", "n"]),
    ("held_text", &["to", "title", "id", "mins", "status"]),
];
const ROTATE_SCHEMA: [(&str, T); 9] = [
    ("window_tokens", T::Int),
    ("soon_pct", T::Int),
    ("now_pct", T::Int),
    ("quiet_user_minutes", T::Int),
    ("quiet_assistant_minutes", T::Int),
    ("due", T::Str),
    ("agent", T::Str),
    ("owner", T::Str),
    ("transcripts_dir", T::Str),
];
const PLANS_SCHEMA: [(&str, T); 4] = [
    ("superior_due_min", T::Int),
    ("marker_dir", T::Str),
    ("approve_keys", T::List),
    ("reject_keys", T::List),
];
const LAUNCH_SCHEMA: [&str; 3] = ["model", "extra_tools", "permission_mode"];

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).unwrap())
}
pub fn loop_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
}
fn loop_every_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^[1-9][0-9]*[mhd]$")
}
pub fn every_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^[1-9][0-9]*[smhd]$")
}
fn due_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^\d+[mhd]$")
}

pub fn nn<'a>(o: &'a Obj, k: &str) -> Option<&'a Value> {
    o.get(k).filter(|v| !v.is_null())
}

pub fn is_int(v: &Value) -> bool {
    v.is_i64() || v.is_u64()
}
fn int_of(v: Option<&Value>) -> Option<i64> {
    v.and_then(|x| x.as_i64())
}
fn is_str(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(_)))
}
fn is_str_ne(v: Option<&Value>) -> bool {
    matches!(v, Some(Value::String(s)) if !s.is_empty())
}
fn is_bool(v: &Value) -> bool {
    v.is_boolean()
}
fn str_is(v: Option<&Value>, s: &str) -> bool {
    matches!(v, Some(Value::String(x)) if x == s)
}
fn has_ws(s: &str) -> bool {
    s.chars().any(|c| c.is_whitespace())
}
fn unknown_keys(o: &Obj, allowed: &[&str]) -> Vec<String> {
    let set: BTreeSet<&String> = o.keys().filter(|k| !allowed.contains(&k.as_str())).collect();
    set.into_iter().cloned().collect()
}
fn hours_ok(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Array(a)) => {
            a.len() == 2 && a.iter().all(|x| is_int(x) && x.as_i64().is_some_and(|n| (0..=24).contains(&n)))
        }
        _ => false,
    }
}
fn days_ok(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Array(a)) => {
            !a.is_empty() && a.iter().all(|x| is_int(x) && x.as_i64().is_some_and(|n| (1..=7).contains(&n)))
        }
        _ => false,
    }
}
fn all_str(a: &[Value]) -> bool {
    a.iter().all(|x| x.is_string())
}

fn template_fields(s: &str) -> Result<Vec<String>, String> {
    formatter_fields(s)
}

/// Placeholder check: Ok(bad names sorted) or Err(template error text).
fn bad_placeholders(s: &str, allowed: &[&str]) -> Result<Vec<String>, String> {
    let fields = template_fields(s)?;
    let set: BTreeSet<String> = fields.into_iter().filter(|f| !allowed.contains(&f.as_str())).collect();
    Ok(set.into_iter().collect())
}

pub fn launch_value_errs(wh: &str, d: &Obj) -> Vec<String> {
    let mut e = Vec::new();
    for k in ["model", "permission_mode"] {
        if let Some(v) = d.get(k) {
            let bad = match v {
                Value::String(s) => s.trim().is_empty() || has_ws(s),
                _ => true,
            };
            if bad {
                e.push(format!("{wh} {k} must be a non-empty string without spaces"));
            }
        }
    }
    if let Some(v) = d.get("extra_tools") {
        let ok = match v {
            Value::Array(a) => a.iter().all(|x| {
                matches!(x, Value::String(s) if !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c == ','))
            }),
            _ => false,
        };
        if !ok {
            e.push(format!("{wh} extra_tools must be a list of tool names (no spaces or commas)"));
        }
    }
    e
}

pub fn skill_path(root: &Path, skill: &str) -> String {
    format!("{}/.claude/skills/{}/SKILL.md", root.display(), skill)
}

fn validate_supervisor(raw: &Obj) -> Vec<String> {
    let mut e = Vec::new();
    if let Some(g) = nn(raw, "supervisor") {
        match g {
            Value::Object(g) => {
                let mut allowed: Vec<&str> = SUPERVISOR_SCHEMA.to_vec();
                allowed.extend(SUPERVISOR_OPTIONAL);
                for k in unknown_keys(g, &allowed) {
                    e.push(format!("[supervisor] unknown key: {}", py_repr(&Value::String(k))));
                }
                if let Some(v) = g.get("rearm_owns_idle") {
                    if !is_bool(v) {
                        e.push("[supervisor] rearm_owns_idle must be true or false".into());
                    }
                }
                if let Some(v) = g.get("disabled_action") {
                    if !matches!(v, Value::String(s) if DISABLED_ACTIONS.contains(&s.as_str())) {
                        e.push(format!("[supervisor] disabled_action must be one of {}", repr_list(&DISABLED_ACTIONS)));
                    }
                }
                if let Some(v) = g.get("disabled_stop_grace_min") {
                    if !(is_int(v) && v.as_i64().is_some_and(|n| n > 0)) {
                        e.push("[supervisor] disabled_stop_grace_min must be a positive integer".into());
                    }
                }
                if let Some(v) = g.get("disabled_pause_prompt") {
                    if !matches!(v, Value::String(s) if !s.is_empty()) {
                        e.push("[supervisor] disabled_pause_prompt must be a non-empty string".into());
                    }
                }
                for k in ["resume_prompt", "coceo_regex"] {
                    if !is_str_ne(g.get(k)) {
                        e.push(format!("[supervisor] {k} must be a non-empty string"));
                    }
                }
                for k in ["notify_gap", "login_tail_lines"] {
                    if !int_of(g.get(k)).is_some_and(|n| n > 0) {
                        e.push(format!("[supervisor] {k} must be a positive integer"));
                    }
                }
                match g.get("coceo_names") {
                    Some(Value::Array(a)) if !a.is_empty() => {
                        if !a.iter().all(|x| matches!(x, Value::String(s) if !s.is_empty())) {
                            e.push("[supervisor] coceo_names must be non-empty strings".into());
                        }
                    }
                    _ => e.push("[supervisor] coceo_names must be a non-empty list".into()),
                }
                if let Some(Value::String(s)) = g.get("coceo_regex") {
                    if !regex_ok(s) {
                        e.push("[supervisor] coceo_regex is not a valid regex".into());
                    }
                }
            }
            _ => e.push("[supervisor] must be a table".into()),
        }
    }

    if let Some(rules_v) = nn(raw, "rule") {
        let rules: Vec<Value> = match rules_v {
            Value::Array(a) if !a.is_empty() => a.clone(),
            _ => {
                e.push("[[rule]] must be a non-empty list of tables".into());
                Vec::new()
            }
        };
        let mut rids: HashSet<String> = HashSet::new();
        for (i, r) in rules.iter().enumerate() {
            let Value::Object(r) = r else {
                e.push(format!("[[rule]] #{} must be a table", i + 1));
                continue;
            };
            let rid = match r.get("id") {
                Some(Value::String(s)) if !s.is_empty() => {
                    if rids.contains(s) {
                        e.push(format!("rule {s}: duplicate id"));
                    }
                    s.clone()
                }
                _ => {
                    e.push(format!("rule[{i}] needs an id"));
                    format!("#{i}")
                }
            };
            rids.insert(rid.clone());
            for k in r.keys() {
                if !RULE_KEYS.contains(&k.as_str()) {
                    e.push(format!("rule {rid}: unknown key {k}"));
                }
            }
            let action = r.get("action");
            if !matches!(action, Some(Value::String(s)) if ACTIONS.contains(&s.as_str())) {
                let mut a = ACTIONS.to_vec();
                a.sort();
                e.push(format!("rule {rid}: action must be one of {}", repr_list(&a)));
            }
            if let Some(h) = r.get("herdr") {
                if !matches!(h, Value::Array(a) if !a.is_empty() && all_str(a)) {
                    e.push(format!("rule {rid}: herdr must be a non-empty list of strings"));
                }
            }
            if let Some(b) = r.get("budget_tier") {
                if !matches!(b, Value::Array(a) if !a.is_empty() && all_str(a)) {
                    e.push(format!("rule {rid}: budget_tier must be a non-empty list of strings"));
                }
            }
            for k in ["state", "output", "decided_regex"] {
                if let Some(v) = r.get(k) {
                    if !matches!(v, Value::String(s) if regex_ok(s)) {
                        e.push(format!("rule {rid}: {k} is not a valid regex"));
                    }
                }
            }
            for k in ["recheck_wait", "nudge_after", "min_gap", "decided_lines", "cooldown"] {
                if let Some(v) = r.get(k) {
                    if !(is_int(v) && v.as_i64().is_some_and(|n| n >= 0)) {
                        e.push(format!("rule {rid}: {k} must be a non-negative integer"));
                    }
                }
            }
            let a = action.and_then(|x| x.as_str());
            if a == Some("route_proposal") {
                for k in ["route_text", "nudge_text"] {
                    if !is_str(r.get(k)) {
                        e.push(format!("rule {rid}: route_proposal needs {k}"));
                    }
                }
            }
            if a == Some("rearm") && !r.get("min_gap").is_some_and(is_int) {
                e.push(format!("rule {rid}: rearm needs min_gap"));
            }
            let has_alert = is_str(r.get("alert_key")) && is_str(r.get("alert_text"));
            if a == Some("alert") && !has_alert {
                e.push(format!("rule {rid}: alert needs alert_key and alert_text"));
            }
            let recheck = r.get("recheck_output").is_some_and(truthy);
            if recheck && !has_alert {
                e.push(format!("rule {rid}: recheck_output needs alert_key and alert_text"));
            }
            if a == Some("restart") && recheck && !r.contains_key("output") {
                e.push(format!("rule {rid}: recheck_output needs an output regex"));
            }
        }
        if let Some(Value::Object(last)) = rules.last() {
            if ["herdr", "state", "output", "budget_tier"].iter().any(|k| last.contains_key(*k)) {
                e.push("the last rule must have no conditions (catch-all)".into());
            }
        }
    }

    if let Some(sv) = nn(raw, "schedule") {
        let scheds: Vec<Value> = match sv {
            Value::Array(a) => a.clone(),
            _ => {
                e.push("[[schedule]] must be a list of tables".into());
                Vec::new()
            }
        };
        let mut sids: HashSet<String> = HashSet::new();
        for (i, s) in scheds.iter().enumerate() {
            let Value::Object(s) = s else {
                e.push(format!("[[schedule]] #{} must be a table", i + 1));
                continue;
            };
            let sid = match s.get("id") {
                Some(Value::String(x)) if !x.is_empty() => {
                    if sids.contains(x) {
                        e.push(format!("schedule {x}: duplicate id"));
                    }
                    x.clone()
                }
                _ => {
                    e.push(format!("schedule[{i}] needs an id"));
                    format!("#{i}")
                }
            };
            sids.insert(sid.clone());
            let kind = s.get("kind").and_then(|x| x.as_str());
            if !kind.is_some_and(|k| KINDS.contains(&k)) {
                e.push(format!("schedule {sid}: kind must be one of {}", repr_list(&KINDS)));
            }
            if !is_str_ne(s.get("prompt")) {
                e.push(format!("schedule {sid}: prompt must be a non-empty string"));
            }
            let target_ok = match s.get("target") {
                Some(Value::String(t)) => {
                    t == "co-ceo"
                        || t == "lead"
                        || raw.get("agent").and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.get("name").and_then(Value::as_str) == Some(t.as_str())))
                }
                _ => false,
            };
            if !target_ok {
                e.push(format!("schedule {sid}: target must be \"co-ceo\", \"lead\" or a declared agent name"));
            }
            if s.get("enabled").is_some_and(|v| !is_bool(v)) {
                e.push(format!("schedule {sid}: enabled must be true or false"));
            }
            if s.get("skip_status").is_some_and(|v| !v.is_array()) {
                e.push(format!("schedule {sid}: skip_status must be a list"));
            }
            if s.contains_key("days") && !days_ok(s.get("days")) {
                e.push(format!("schedule {sid}: days must be a list of 1..7"));
            }
            if kind == Some("slots") {
                let ok = matches!(s.get("hours"), Some(Value::Array(a)) if !a.is_empty()
                    && a.iter().all(|x| is_int(x) && x.as_i64().is_some_and(|n| (0..=23).contains(&n))));
                if !ok {
                    e.push(format!("schedule {sid}: slots need hours as a list of 0..23"));
                }
            }
            if kind == Some("interval") {
                let ws: Vec<Value> = match s.get("windows") {
                    Some(Value::Array(a)) if !a.is_empty() => a.clone(),
                    _ => {
                        e.push(format!("schedule {sid}: interval needs windows"));
                        Vec::new()
                    }
                };
                for (j, w) in ws.iter().enumerate() {
                    let Value::Object(w) = w else {
                        e.push(format!("schedule {sid} window {j}: must be a table"));
                        continue;
                    };
                    if !int_of(w.get("gap")).is_some_and(|n| n > 0) {
                        e.push(format!("schedule {sid} window {j}: gap must be a positive integer"));
                    }
                    if let Some(when) = w.get("when") {
                        if !matches!(when, Value::String(s) if s == "day" || s == "quiet") {
                            e.push(format!("schedule {sid} window {j}: when must be day or quiet"));
                        }
                    } else if !hours_ok(w.get("hours")) {
                        e.push(format!("schedule {sid} window {j}: needs hours [start, end] or when"));
                    }
                    if w.contains_key("days") && !days_ok(w.get("days")) {
                        e.push(format!("schedule {sid} window {j}: days must be a list of 1..7"));
                    }
                }
            }
        }
    }
    e
}

fn validate_loops(loops: &Value, root: &Path, manifest: bool, agent_names: &HashSet<String>) -> Vec<String> {
    let Value::Array(loops) = loops else {
        return vec!["[[loop]] must be a list of tables".into()];
    };
    let mut e = Vec::new();
    let mut ids: HashSet<String> = HashSet::new();
    for (i, lp) in loops.iter().enumerate() {
        let Value::Object(lp) = lp else {
            e.push(format!("[[loop]] #{} must be a table", i + 1));
            continue;
        };
        let lid = match lp.get("id") {
            Some(Value::String(s)) if loop_name_re().is_match(s) => {
                if ids.contains(s) {
                    e.push(format!("loop {s}: duplicate id"));
                }
                s.clone()
            }
            _ => {
                e.push(format!("loop[{i}] needs an id (letters, digits, . _ -)"));
                format!("#{i}")
            }
        };
        ids.insert(lid.clone());
        for k in unknown_keys(lp, &LOOP_KEYS) {
            e.push(format!("loop {lid}: unknown key {k}"));
        }
        if !manifest && !matches!(lp.get("agent"), Some(Value::String(a)) if agent_names.contains(a)) {
            e.push(format!("loop {lid}: agent must be an [[agent]] name"));
        }
        if !matches!(lp.get("every"), Some(Value::String(s)) if loop_every_re().is_match(s)) {
            e.push(format!("loop {lid}: every must look like 90m, 6h or 1d"));
        }
        match lp.get("skill") {
            Some(Value::String(sk)) if loop_name_re().is_match(sk) => {
                if !manifest && !Path::new(&skill_path(root, sk)).is_file() {
                    e.push(format!("loop {lid}: skill file not found: {}", skill_path(root, sk)));
                }
            }
            _ => e.push(format!("loop {lid}: skill must be a skill directory name")),
        }
        if lp.get("enabled").is_some_and(|v| !is_bool(v)) {
            e.push(format!("loop {lid}: enabled must be true or false"));
        }
    }
    e
}

fn check_typed(e: &mut Vec<String>, sec: &str, tbl: &Obj, schema: &[(&str, T)], with_got: bool) {
    for (k, typ) in schema {
        let Some(v) = tbl.get(*k) else { continue };
        match typ {
            T::Int => {
                if with_got {
                    if !is_int(v) {
                        e.push(format!("[{sec}] {k} must be an integer, got {}", value_type_name(v)));
                    } else if v.as_i64().is_some_and(|n| n < 1) {
                        e.push(format!("[{sec}] {k} must be >= 1, got {v}"));
                    }
                } else if !is_int(v) || v.as_i64().is_some_and(|n| n < 1) {
                    e.push(format!("[{sec}] {k} must be an integer >= 1"));
                }
            }
            T::Str => {
                if !matches!(v, Value::String(s) if !s.trim().is_empty()) {
                    e.push(format!("[{sec}] {k} must be a non-empty string"));
                }
            }
            T::List => {
                if !with_got && sec == "plans" {
                    if !matches!(v, Value::Array(a) if !a.is_empty()
                        && a.iter().all(|x| matches!(x, Value::String(s) if !s.is_empty())))
                    {
                        e.push(format!("[{sec}] {k} must be a non-empty list of strings"));
                    }
                } else if !v.is_array() {
                    e.push(format!("[{sec}] {k} must be a list"));
                }
            }
        }
    }
}

/// Errors on the internal dict (empty means valid). `manifest` is true when it came from the YAML manifest.
pub fn validate_raw(raw: &Value, root: &Path, manifest: bool) -> Vec<String> {
    let mut errs = Vec::new();
    let Value::Object(raw) = raw else {
        return vec!["config root is not a table".into()];
    };
    let top: Vec<&str> = vec![
        "globals", "lead_alarm", "watchdog", "ledger", "repo", "agent", "front_guard", "relay", "rotate",
        "plans", "supervisor", "rule", "schedule", "launch", "loop", "_approval_policies",
    ];
    for k in unknown_keys(raw, &top) {
        errs.push(format!("unknown top-level key: {}", py_repr(&Value::String(k))));
    }

    for (section, keys) in SCHEMA.iter() {
        let tbl = match raw.get(*section) {
            None | Some(Value::Null) => {
                errs.push(format!("missing section [{section}]"));
                continue;
            }
            Some(Value::Object(t)) => t,
            Some(_) => {
                errs.push(format!("[{section}] must be a table"));
                continue;
            }
        };
        let mut names: Vec<&str> = keys.iter().map(|(k, _)| *k).collect();
        if *section == "globals" {
            names.extend(GLOBALS_OPTIONAL.iter().map(|(k, _)| *k));
            check_typed(&mut errs, "globals", tbl, &GLOBALS_OPTIONAL, true);
        }
        for k in unknown_keys(tbl, &names) {
            errs.push(format!("[{section}] unknown key: {}", py_repr(&Value::String(k))));
        }
        for (k, typ) in keys.iter() {
            let Some(v) = tbl.get(*k) else {
                errs.push(format!("[{section}] missing required key: {k}"));
                continue;
            };
            match typ {
                T::Int => {
                    if !is_int(v) {
                        errs.push(format!("[{section}] {k} must be an integer, got {}", value_type_name(v)));
                    } else if v.as_i64().is_some_and(|n| n < 1) {
                        errs.push(format!("[{section}] {k} must be >= 1, got {v}"));
                    }
                }
                T::Str => {
                    if !matches!(v, Value::String(s) if !s.trim().is_empty()) {
                        errs.push(format!("[{section}] {k} must be a non-empty string"));
                    }
                }
                T::List => {
                    if !v.is_array() {
                        errs.push(format!("[{section}] {k} must be a list"));
                    }
                }
            }
        }
        for (sec, key, allowed) in PLACEHOLDERS.iter() {
            if sec != section {
                continue;
            }
            let Some(Value::String(s)) = tbl.get(*key) else { continue };
            match bad_placeholders(s, allowed) {
                Err(m) => errs.push(format!("[{section}] {key} has a bad template: {m}")),
                Ok(bad) => {
                    if !bad.is_empty() {
                        errs.push(format!(
                            "[{section}] {key} uses unknown placeholder(s) {}; allowed: {}",
                            repr_list(&bad),
                            repr_list(&sorted(allowed))
                        ));
                    }
                }
            }
        }
    }

    if let Some(rl) = nn(raw, "relay") {
        match rl {
            Value::Object(rl) => {
                let names: Vec<&str> = RELAY_SCHEMA.iter().map(|(k, _)| *k).collect();
                for k in unknown_keys(rl, &names) {
                    errs.push(format!("[relay] unknown key: {}", py_repr(&Value::String(k))));
                }
                check_typed(&mut errs, "relay", rl, &RELAY_SCHEMA, false);
                if let Some(Value::String(d)) = rl.get("due") {
                    if !due_re().is_match(d) {
                        errs.push(format!("[relay] due must look like 15m, 2h or 1d, got {}", py_repr(&Value::String(d.clone()))));
                    }
                }
                for (k, allowed) in RELAY_PLACEHOLDERS.iter() {
                    if let Some(Value::String(s)) = rl.get(*k) {
                        match bad_placeholders(s, allowed) {
                            Err(m) => errs.push(format!("[relay] {k} has a bad template: {m}")),
                            Ok(bad) => {
                                if !bad.is_empty() {
                                    errs.push(format!(
                                        "[relay] {k} uses unknown placeholder(s) {}; allowed: {}",
                                        repr_list(&bad),
                                        repr_list(&sorted(allowed))
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            _ => errs.push("[relay] must be a table".into()),
        }
    }

    if let Some(la) = nn(raw, "launch") {
        match la {
            Value::Object(la) => {
                for k in unknown_keys(la, &LAUNCH_SCHEMA) {
                    errs.push(format!("[launch] unknown key: {}", py_repr(&Value::String(k))));
                }
                errs.extend(launch_value_errs("[launch]", la));
            }
            _ => errs.push("[launch] must be a table".into()),
        }
    }

    if let Some(ro) = nn(raw, "rotate") {
        match ro {
            Value::Object(ro) => {
                let names: Vec<&str> = ROTATE_SCHEMA.iter().map(|(k, _)| *k).collect();
                for k in unknown_keys(ro, &names) {
                    errs.push(format!("[rotate] unknown key: {}", py_repr(&Value::String(k))));
                }
                check_typed(&mut errs, "rotate", ro, &ROTATE_SCHEMA, false);
                if let Some(Value::String(d)) = ro.get("due") {
                    if !due_re().is_match(d) {
                        errs.push(format!("[rotate] due must look like 30m, 2h or 1d, got {}", py_repr(&Value::String(d.clone()))));
                    }
                }
            }
            _ => errs.push("[rotate] must be a table".into()),
        }
    }

    if let Some(pl) = nn(raw, "plans") {
        match pl {
            Value::Object(pl) => {
                let names: Vec<&str> = PLANS_SCHEMA.iter().map(|(k, _)| *k).collect();
                for k in unknown_keys(pl, &names) {
                    errs.push(format!("[plans] unknown key: {}", py_repr(&Value::String(k))));
                }
                check_typed(&mut errs, "plans", pl, &PLANS_SCHEMA, false);
            }
            _ => errs.push("[plans] must be a table".into()),
        }
    }

    if let Some(Value::Object(g)) = raw.get("globals") {
        if let Some(Value::Array(qh)) = g.get("quiet_hours") {
            if qh.len() != 2 || !qh.iter().all(|x| is_int(x) && x.as_i64().is_some_and(|n| (0..=23).contains(&n))) {
                errs.push("[globals] quiet_hours must be two integers between 0 and 23".into());
            }
        }
    }

    match raw.get("repo") {
        Some(Value::Array(repos)) if !repos.is_empty() => {
            let mut seen: HashSet<String> = HashSet::new();
            for (i, r) in repos.iter().enumerate() {
                let Value::Object(r) = r else {
                    errs.push(format!("[[repo]] #{} must be a table", i + 1));
                    continue;
                };
                for k in unknown_keys(r, &["name", "auto_merge"]) {
                    errs.push(format!("[[repo]] #{} unknown key: {}", i + 1, py_repr(&Value::String(k))));
                }
                let name = match r.get("name") {
                    Some(Value::String(n)) if !n.is_empty() => n.clone(),
                    _ => {
                        errs.push(format!("[[repo]] #{} name must be a non-empty string", i + 1));
                        continue;
                    }
                };
                if seen.contains(&name) {
                    errs.push(format!("[[repo]] duplicate name: {name}"));
                }
                seen.insert(name.clone());
                match r.get("auto_merge") {
                    Some(Value::Bool(am)) => {
                        let allowed = allowed_auto_merge();
                        if *am && !allowed.iter().any(|a| a.as_str() == name.as_str()) {
                            let refs: Vec<&str> = allowed.iter().map(String::as_str).collect();
                            errs.push(format!(
                                "[[repo]] {name}: auto_merge = true is not allowed (allowed only for {})",
                                repr_list(&refs)
                            ));
                        }
                    }
                    _ => errs.push(format!("[[repo]] {name}: auto_merge must be true or false")),
                }
            }
        }
        _ => errs.push("missing [[repo]] entries".into()),
    }

    let mut names: HashSet<String> = HashSet::new();
    let agents = raw.get("agent");
    match agents {
        Some(Value::Array(agents)) if !agents.is_empty() => {
            for (i, a) in agents.iter().enumerate() {
                let n1 = i + 1;
                let Value::Object(a) = a else {
                    errs.push(format!("[[agent]] #{n1} must be a table"));
                    continue;
                };
                let mut allowed: Vec<&str> = AGENT_KEYS.to_vec();
                allowed.extend(AGENT_KEYS_EXTRA);
                for k in unknown_keys(a, &allowed) {
                    errs.push(format!("[[agent]] #{n1} unknown key: {}", py_repr(&Value::String(k))));
                }
                for k in ["name", "role"] {
                    if !is_str_ne(a.get(k)) {
                        errs.push(format!("[[agent]] #{n1} {k} must be a non-empty string"));
                    }
                }
                for k in ["agent_type", "bucket", "state_file"] {
                    if let Some(v) = a.get(k) {
                        if !matches!(v, Value::String(s) if !s.is_empty()) {
                            errs.push(format!("[[agent]] #{n1} {k} must be a non-empty string"));
                        }
                    }
                }
                for k in ["supervised", "enabled", "lead"] {
                    if a.get(k).is_some_and(|v| !is_bool(v)) {
                        errs.push(format!("[[agent]] #{n1} {k} must be true or false"));
                    }
                }
                if let Some(b) = a.get("base") {
                    if !matches!(b, Value::String(s) if !s.trim().is_empty() && !has_ws(s)) {
                        errs.push(format!("[[agent]] #{n1} base must be a non-empty string without spaces"));
                    }
                }
                errs.extend(launch_value_errs(&format!("[[agent]] #{n1}"), a));
                if let Some(ap) = a.get("approvals") {
                    // With approval_policies declared, _manifest_errors owns the value check (its own message).
                    if !matches!(ap, Value::String(s) if APPROVALS_VALUES.contains(&s.as_str()))
                        && !raw.contains_key("_approval_policies")
                    {
                        errs.push(format!("[[agent]] #{n1} approvals must be one of {}", repr_list(&APPROVALS_VALUES)));
                    }
                }
                if a.get("builtin").is_some_and(|v| *v != Value::Bool(true)) {
                    errs.push(format!("[[agent]] #{n1} builtin must be true (or omitted)"));
                }
                if a.get("builtin") == Some(&Value::Bool(true)) {
                    if !str_is(a.get("name"), BUILTIN_NAME) {
                        let got = a.get("name").map(py_repr).unwrap_or_else(|| "None".into());
                        errs.push(format!(
                            "[[agent]] #{n1} the only built-in agent is {}, got {got}",
                            py_repr(&Value::String(BUILTIN_NAME.into()))
                        ));
                    }
                    if !matches!(a.get("strategy"), Some(Value::String(s)) if STRATEGIES.contains(&s.as_str())) {
                        errs.push(format!("[[agent]] #{n1} strategy must be one of {}", repr_list(&STRATEGIES)));
                    }
                    if !matches!(a.get("every"), Some(Value::String(s)) if every_re().is_match(s)) {
                        errs.push(format!("[[agent]] #{n1} every must look like 60s, 5m or 1h"));
                    }
                    if !is_str_ne(a.get("skill")) {
                        errs.push(format!("[[agent]] #{n1} skill must name a declared skill"));
                    }
                    let mut ok: Vec<&str> = BUILTIN_KEYS.to_vec();
                    ok.extend(["name", "role", "approvals"]);
                    for k in unknown_keys(a, &ok) {
                        errs.push(format!("[[agent]] #{n1} {} is not allowed on a built-in agent", py_repr(&Value::String(k))));
                    }
                    if a.contains_key("approvals") {
                        errs.push(format!("[[agent]] #{n1} a built-in agent cannot have approvals"));
                    }
                } else {
                    for k in ["strategy", "every", "skill"] {
                        if a.contains_key(k) {
                            errs.push(format!(
                                "[[agent]] #{n1} {} is only for the built-in agent (builtin: true)",
                                py_repr(&Value::String(k.into()))
                            ));
                        }
                    }
                }
                if let Some(Value::String(sf)) = a.get("state_file") {
                    match bad_placeholders(sf, &STATE_FILE_PLACEHOLDERS) {
                        Err(m) => errs.push(format!("[[agent]] #{n1} state_file has a bad template: {m}")),
                        Ok(bad) => {
                            if !bad.is_empty() {
                                errs.push(format!(
                                    "[[agent]] #{n1} state_file uses unknown placeholder(s) {}; allowed: {}",
                                    repr_list(&bad),
                                    repr_list(&sorted(&STATE_FILE_PLACEHOLDERS))
                                ));
                            }
                        }
                    }
                }
                if raw.contains_key("supervisor")
                    && str_is(a.get("role"), "employee")
                    && a.get("supervised") != Some(&Value::Bool(false))
                {
                    for k in ["agent_type", "bucket", "state_file"] {
                        if !a.contains_key(k) {
                            let nm = a.get("name").map(|v| match v {
                                Value::String(s) => s.clone(),
                                o => py_repr(o),
                            });
                            errs.push(format!(
                                "[[agent]] #{n1} ({}): supervised employee needs {k}",
                                nm.unwrap_or_else(|| "None".into())
                            ));
                        }
                    }
                }
                if let Some(Value::String(n)) = a.get("name") {
                    if names.contains(n) {
                        errs.push(format!("[[agent]] duplicate name: {n}"));
                    }
                    names.insert(n.clone());
                }
            }
        }
        _ => errs.push("missing [[agent]] entries".into()),
    }

    if let Some(Value::Array(agents)) = agents {
        let built: Vec<&Value> = agents
            .iter()
            .filter_map(|a| match a {
                Value::Object(o) if o.get("builtin") == Some(&Value::Bool(true)) => Some(o.get("name").unwrap_or(&Value::Null)),
                _ => None,
            })
            .collect();
        if built.len() > 1 {
            errs.push(format!(
                "only one built-in supervisor is allowed, got [{}]",
                built.iter().map(|v| py_repr(v)).collect::<Vec<_>>().join(", ")
            ));
        }
        let gated: Vec<String> = agents
            .iter()
            .filter_map(|a| match a {
                Value::Object(o) if o.contains_key("approvals") => {
                    Some(o.get("name").map(py_repr).unwrap_or_else(|| "None".into()))
                }
                _ => None,
            })
            .collect();
        if !gated.is_empty() && built.is_empty() {
            errs.push(format!(
                "approvals on [{}] needs the built-in {} agent (builtin: true)",
                gated.join(", "),
                py_repr(&Value::String(BUILTIN_NAME.into()))
            ));
        }
    }

    if let Some(fg) = nn(raw, "front_guard") {
        match fg {
            Value::Object(fg) => {
                for k in unknown_keys(fg, &["owners"]) {
                    errs.push(format!("[front_guard] unknown key: {}", py_repr(&Value::String(k))));
                }
                match fg.get("owners") {
                    Some(Value::Object(owners)) if !owners.is_empty() => {
                        for (path, who) in owners {
                            match who {
                                Value::String(w) if !w.is_empty() => {
                                    if !names.is_empty() && !names.contains(w) {
                                        errs.push(format!(
                                            "[front_guard.owners] {}: {} is not in [[agent]]",
                                            py_repr(&Value::String(path.clone())),
                                            py_repr(who)
                                        ));
                                    }
                                }
                                _ => errs.push(format!(
                                    "[front_guard.owners] {} must map to an employee name",
                                    py_repr(&Value::String(path.clone()))
                                )),
                            }
                        }
                    }
                    _ => errs.push("[front_guard.owners] must be a non-empty table of path prefix = employee".into()),
                }
            }
            _ => errs.push("[front_guard] must be a table".into()),
        }
    }

    errs.extend(validate_supervisor(raw));
    if let Some(lp) = raw.get("loop") {
        errs.extend(validate_loops(lp, root, manifest, &names));
    }

    if let Some(Value::Object(la)) = raw.get("lead_alarm") {
        if let Some(Value::String(ag)) = la.get("agent") {
            if !names.is_empty() && !names.contains(ag) {
                errs.push(format!("[lead_alarm] agent {} is not in [[agent]]", py_repr(&Value::String(ag.clone()))));
            }
        }
    }
    errs
}

fn sorted(items: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = items.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

#[cfg(test)]
mod budget_tier_tests {
    use super::*;
    use serde_json::json;

    fn rules_errs(rule: Value) -> Vec<String> {
        let raw = json!({"rule": [rule, {"id": "rest", "action": "leave"}]});
        validate_supervisor(raw.as_object().unwrap())
    }

    #[test]
    fn validate_accepts_budget_tier() {
        let e = rules_errs(json!({"id": "budget-paused", "budget_tier": ["paused"], "action": "leave"}));
        assert!(e.is_empty(), "{e:?}");
    }

    #[test]
    fn validate_rejects_bad_budget_tier() {
        let e = rules_errs(json!({"id": "b", "budget_tier": "paused", "action": "leave"}));
        assert!(e.iter().any(|x| x.contains("budget_tier must be")), "{e:?}");
    }

    #[test]
    fn budget_tier_rule_cannot_be_the_catch_all() {
        let raw = json!({"rule": [{"id": "b", "budget_tier": ["paused"], "action": "leave"}]});
        let e = validate_supervisor(raw.as_object().unwrap());
        assert!(e.iter().any(|x| x.contains("catch-all")), "{e:?}");
    }
}
