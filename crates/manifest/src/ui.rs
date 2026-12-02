//! `ui:` on a machine: named sequences of steps (see `hd_machine::ui`), parsed from the manifest node.
use hd_machine::ui::{parse_duration_ms, valid_var, Match, Pick, RunMode, Sequence, Step, DEFAULT_TIMEOUT_MS, SECRET_RULE};
use std::collections::HashSet;

use crate::node::{Key, Node};

const ACTIONS: [&str; 11] = ["open", "wait_text", "click_text", "key", "type", "type_secret", "wait", "notify", "expect_text_any", "ask", "type_var"];
/// Modifier keys of a step, next to its one action.
const MODIFIERS: [&str; 7] = ["timeout", "exact", "nth", "pick", "not_text", "into", "offset"];
const TEXT_ACTS: [&str; 3] = ["wait_text", "click_text", "expect_text_any"];
const SEQ_KEYS: [&str; 4] = ["run", "check", "steps", "before_exec"];

fn text(n: &Node) -> Option<&str> {
    n.as_str().filter(|s| !s.trim().is_empty() && !s.contains('\0'))
}

fn step(wh: &str, n: &Node, secrets: &HashSet<&str>, has_secrets: bool, e: &mut Vec<String>) -> Option<Step> {
    let Some(m) = n.as_map() else {
        e.push(format!("{wh}: must be a map with one action ({})", ACTIONS.join(", ")));
        return None;
    };
    let acts: Vec<&Key> = m.keys().filter(|k| k.as_str().is_some_and(|s| ACTIONS.contains(&s))).collect();
    for k in m.keys() {
        if !k.as_str().is_some_and(|s| ACTIONS.contains(&s) || MODIFIERS.contains(&s)) {
            e.push(format!("{wh}: unknown key {}", k.repr()));
        }
    }
    if acts.len() != 1 {
        e.push(format!("{wh}: must have exactly one action of {}", ACTIONS.join(", ")));
        return None;
    }
    let act = acts[0].as_str().unwrap_or("");
    let v = &m[acts[0]];
    let timeout = match m.get(&Key::s("timeout")) {
        None => DEFAULT_TIMEOUT_MS,
        Some(t) => {
            if !TEXT_ACTS.contains(&act) && act != "ask" {
                e.push(format!("{wh}: timeout only applies to wait_text, click_text, expect_text_any and ask"));
            }
            t.as_str().and_then(parse_duration_ms).unwrap_or_else(|| {
                e.push(format!("{wh}: timeout must look like 30s, 2m or 500ms"));
                DEFAULT_TIMEOUT_MS
            })
        }
    };
    let mut mt = Match::default();
    for key in ["exact", "nth", "pick", "not_text"] {
        if m.contains_key(&Key::s(key)) && !TEXT_ACTS.contains(&act) {
            e.push(format!("{wh}: {key} only applies to wait_text, click_text and expect_text_any"));
        }
    }
    if let Some(x) = m.get(&Key::s("exact")) {
        match x.as_bool() {
            Some(b) => mt.exact = b,
            None => e.push(format!("{wh}: exact must be true or false")),
        }
    }
    if let Some(x) = m.get(&Key::s("nth")) {
        match x.as_i64().filter(|n| *n >= 1) {
            Some(n) => mt.nth = Some(n as usize),
            None => e.push(format!("{wh}: nth must be a whole number from 1 (the first match)")),
        }
    }
    if let Some(x) = m.get(&Key::s("pick")) {
        match x.as_str().and_then(Pick::parse) {
            Some(p) => mt.pick = p,
            None => e.push(format!("{wh}: pick must be first, last, lowest or highest")),
        }
    }
    if mt.nth.is_some() && m.contains_key(&Key::s("pick")) {
        e.push(format!("{wh}: nth and pick cannot be combined"));
    }
    if let Some(x) = m.get(&Key::s("not_text")) {
        match text(x) {
            Some(t) => mt.not_text = Some(t.to_string()),
            None => e.push(format!("{wh}: not_text must be the text that must not be on screen")),
        }
    }
    if let Some(x) = m.get(&Key::s("offset")) {
        if act != "click_text" {
            e.push(format!("{wh}: offset only applies to click_text"));
        }
        let xy: Option<Vec<i64>> = x.as_seq().map(|l| l.iter().filter_map(|n| n.as_i64()).collect());
        match xy.filter(|v| v.len() == 2 && v.iter().all(|n| n.abs() <= 4000)) {
            Some(v) => mt.offset = Some((v[0] as i32, v[1] as i32)),
            None => e.push(format!("{wh}: offset must be [x, y] in screen pixels, for example [380, 0]")),
        }
    }
    if m.contains_key(&Key::s("into")) && act != "ask" {
        e.push(format!("{wh}: into only applies to ask"));
    }
    let mut bad = |what: &str| {
        e.push(format!("{wh}: {act} must be {what}"));
        None
    };
    match act {
        "open" => match text(v) {
            Some(t) if !t.chars().any(char::is_whitespace) || t.starts_with('/') => Some(Step::Open(t.to_string())),
            _ => bad("a URL, a bundle id or an app path"),
        },
        "wait_text" => text(v).map(|t| Step::WaitText { text: t.to_string(), m: mt.clone(), timeout_ms: timeout }).or_else(|| bad("the text to wait for")),
        "click_text" => text(v).map(|t| Step::ClickText { text: t.to_string(), m: mt.clone(), timeout_ms: timeout }).or_else(|| bad("the text to click")),
        "key" => match text(v) {
            Some(k) => match hd_machine::vnc::parse_chord(k) {
                Ok(_) => Some(Step::Key(k.to_string())),
                Err(why) => {
                    e.push(format!("{wh}: key {k}: {why}"));
                    None
                }
            },
            None => bad("a key like enter, tab, esc or cmd+a"),
        },
        "type" => match v.as_str() {
            Some(t) if !t.is_empty() && t.chars().all(|c| (' '..='~').contains(&c)) => Some(Step::Type(t.to_string())),
            _ => bad("a non-empty string of printable ASCII (quote numbers; secrets go in type_secret)"),
        },
        "type_secret" => match v.as_str() {
            Some(t) if !has_secrets => {
                e.push(format!("{wh}: type_secret {t} needs a secrets block that lists it under names"));
                None
            }
            Some(t) if !secrets.contains(t) => {
                e.push(format!("{wh}: type_secret {t} is not listed under secrets names"));
                None
            }
            Some(t) => Some(Step::TypeSecret(t.to_string())),
            None => bad("the name of a secret"),
        },
        "wait" => match v.as_str().and_then(parse_duration_ms) {
            Some(ms) => Some(Step::WaitMs(ms)),
            None => bad("a duration like 2s, 500ms or 1m"),
        },
        "notify" => text(v).map(|t| Step::Notify(t.to_string())).or_else(|| bad("a message")),
        "expect_text_any" => match v.as_seq() {
            Some(s) if !s.is_empty() && s.iter().all(|x| text(x).is_some()) => {
                Some(Step::ExpectTextAny { texts: s.iter().filter_map(|x| x.as_str().map(String::from)).collect(), m: mt.clone(), timeout_ms: timeout })
            }
            _ => bad("a non-empty list of texts"),
        },
        "ask" => {
            let into = m.get(&Key::s("into")).and_then(|i| i.as_str()).filter(|i| valid_var(i));
            match (text(v), into) {
                (Some(p), Some(i)) => Some(Step::Ask { prompt: p.to_string(), into: i.to_string(), timeout_ms: timeout }),
                (None, _) => bad("the prompt shown to the human"),
                (_, None) => {
                    e.push(format!("{wh}: ask needs into: <name> (letters, digits, - and _)"));
                    None
                }
            }
        }
        "type_var" => match v.as_str().filter(|n| valid_var(n)) {
            Some(n) => Some(Step::TypeVar(n.to_string())),
            None => bad("the name given to an earlier ask's into"),
        },
        _ => None,
    }
}

/// The sequences under `ui:` and every problem found. `secrets_names` are the machine's declared secret names.
pub fn parse(wh: &str, n: &Node, secrets_names: Option<&[String]>) -> (Vec<Sequence>, Vec<String>) {
    let mut e = Vec::new();
    let mut out = Vec::new();
    let Some(m) = n.as_map() else {
        e.push(format!("{wh}: ui must be a map of sequence name to {{run, check, steps}}"));
        return (out, e);
    };
    let names: HashSet<&str> = secrets_names.unwrap_or_default().iter().map(String::as_str).collect();
    for (k, spec) in m {
        let name = k.py_str();
        let ws = format!("{wh}: ui {name}");
        if !k.as_str().is_some_and(|s| crate::raw::loop_name_re().is_match(s)) {
            e.push(format!("{wh}: ui sequence name {} must be letters, digits, . _ -", k.repr()));
            continue;
        }
        let Some(sm) = spec.as_map() else {
            e.push(format!("{ws}: must be a map with run, check and steps"));
            continue;
        };
        for sk in sm.keys() {
            if !sk.as_str().is_some_and(|s| SEQ_KEYS.contains(&s)) {
                e.push(format!("{ws}: unknown key {}", sk.repr()));
            }
        }
        let run = match sm.get(&Key::s("run")) {
            None => RunMode::Manual,
            Some(r) => r.as_str().and_then(RunMode::parse).unwrap_or_else(|| {
                e.push(format!("{ws}: run must be once, always or manual"));
                RunMode::Manual
            }),
        };
        let check = match sm.get(&Key::s("check")) {
            None => None,
            Some(c) => match text(c) {
                Some(c) => Some(c.to_string()),
                None => {
                    e.push(format!("{ws}: check must be a guest shell command (exit 0 means already done)"));
                    None
                }
            },
        };
        let before_exec = match sm.get(&Key::s("before_exec")) {
            None => false,
            Some(b) => b.as_bool().unwrap_or_else(|| {
                e.push(format!("{ws}: before_exec must be true or false"));
                false
            }),
        };
        let mut steps = Vec::new();
        match sm.get(&Key::s("steps")).and_then(|s| s.as_seq()) {
            Some(items) if !items.is_empty() => {
                for (i, it) in items.iter().enumerate() {
                    if let Some(s) = step(&format!("{ws} step {}", i + 1), it, &names, secrets_names.is_some(), &mut e) {
                        steps.push(s);
                    }
                }
            }
            _ => e.push(format!("{ws}: steps must be a non-empty list")),
        }
        // the safety rules, checked on the raw steps so a typo elsewhere does not hide them
        let items: Vec<&Node> = sm.get(&Key::s("steps")).and_then(|s| s.as_seq()).map(|s| s.iter().collect()).unwrap_or_default();
        let act_of = |it: &Node| it.as_map().and_then(|m| m.keys().filter_map(|k| k.as_str()).find(|k| ACTIONS.contains(k)).map(String::from));
        let mut asked: Vec<String> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let a = act_of(it);
            if a.as_deref() == Some("type_secret") {
                let ok = i > 0
                    && match (act_of(items[i - 1]).as_deref(), items[i - 1].as_map()) {
                        (Some("click_text"), _) => true,
                        (Some("wait_text"), Some(pm)) => pm.get(&Key::s("exact")).and_then(|x| x.as_bool()) == Some(true),
                        _ => false,
                    };
                if !ok {
                    e.push(format!("{ws} step {}: {SECRET_RULE}", i + 1));
                }
            }
            match a.as_deref() {
                Some("ask") => {
                    if let Some(n) = it.as_map().and_then(|m| m.get(&Key::s("into"))).and_then(|x| x.as_str()) {
                        asked.push(n.to_string());
                    }
                }
                Some("type_var") => {
                    let n = it.as_map().and_then(|m| m.get(&Key::s("type_var"))).and_then(|x| x.as_str()).unwrap_or("");
                    if !asked.iter().any(|a| a == n) {
                        e.push(format!("{ws} step {}: type_var {n} has no earlier ask into {n}", i + 1));
                    }
                }
                _ => {}
            }
        }
        out.push(Sequence { name, run, check, before_exec, steps });
    }
    (out, e)
}
