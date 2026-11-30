//! Escalation: one ledger item per distinct dialog (source `approval:<agent>:<hash>`) and one throttled
//! text. approver.py 367-418. The hook path spawns the same commands detached so the hook stays fast.
use crate::env::Env;
use crate::util::{one_line, redact, run_cmd};
use serde_json::Value;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Duration;

/// An open ledger item with this source, by folding `<ledger_dir>/*.jsonl` (open, then close or drop).
pub fn open_item_exists(env: &Env, src: &str) -> Option<String> {
    let rd = std::fs::read_dir(&env.ledger_dir).ok()?;
    let mut open: Vec<(String, String)> = Vec::new(); // (id, source)
    let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
    for e in rd.flatten() {
        if e.path().extension().is_none_or(|x| x != "jsonl") {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(e.path()) else { continue };
        for ln in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(ln) else { continue };
            let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("").to_string();
            match v.get("ev").and_then(|x| x.as_str()) {
                Some("open") => {
                    open.push((id, v.get("source").and_then(|s| s.as_str()).unwrap_or("").to_string()));
                }
                Some("close") | Some("drop") => {
                    done.insert(id);
                }
                _ => {}
            }
        }
    }
    open.into_iter().find(|(id, s)| s == src && !done.contains(id)).map(|(id, _)| id)
}

/// The `add` command line, or None when `globals.ledger_script` is not set.
fn ledger_args(env: &Env, title: &str, src: &str) -> Option<Vec<String>> {
    let ledger = env.ledger_script.as_deref()?;
    Some(
        [
            env.python.as_str(), ledger, "add", "--owner", "coordinator", "--kind", "blocked", "--to",
            env.owner.as_str(), "--title", title, "--due", "15m", "--source", src,
        ]
        .iter()
        .map(|s| s.to_string())
        .collect(),
    )
}

/// `<ledger_script> add`, waiting for the id.
pub fn ledger_add(env: &Env, title: &str, src: &str) -> Result<String, String> {
    let Some(argv) = ledger_args(env, title, src) else { return Err("no globals.ledger_script".into()) };
    let (rc, out, err) = run_cmd(&argv, Duration::from_secs(30), None, None);
    if rc != 0 {
        let e = err.trim();
        return Err(if e.is_empty() { "ledger add failed".into() } else { e.into() });
    }
    Ok(out.trim().to_string())
}

fn spawn_detached(argv: &[String]) {
    let Some((prog, args)) = argv.split_first() else { return };
    let _ = Command::new(prog)
        .args(args)
        .env("PATH", crate::util::extended_path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// True when the marker says a text for this agent went out less than notify_gap ago.
fn throttled(env: &Env, agent: &str) -> bool {
    let m = env.state_dir.join(format!("notify-{agent}"));
    match std::fs::metadata(&m).and_then(|md| md.modified()).ok().and_then(|t| t.elapsed().ok()) {
        Some(age) => age.as_secs_f64() < env.gap as f64,
        None => false,
    }
}

fn touch_marker(env: &Env, agent: &str) {
    let _ = std::fs::create_dir_all(&env.state_dir);
    let _ = std::fs::File::create(env.state_dir.join(format!("notify-{agent}")));
}

/// One text per agent per notify_gap, through the notify command.
pub fn throttled_text(env: &Env, agent: &str, text: &str, detached: bool) -> &'static str {
    if throttled(env, agent) {
        return "text throttled";
    }
    touch_marker(env, agent);
    let argv = vec![env.notify.clone(), text.to_string()];
    if detached {
        spawn_detached(&argv);
        return "text queued";
    }
    let (rc, _, _) = run_cmd(&argv, Duration::from_secs(120), None, None);
    if rc == 0 { "text sent" } else { "text FAILED (notify exit)" }
}

/// Screen path (approver.escalate): `(note, ledger id)`.
pub fn escalate_screen(env: &Env, agent: &str, pane: &str, kind: &str, question: &str, hash: &str, reason: &str, dry: bool) -> (String, Option<String>) {
    let question = redact(question).as_str().to_string();
    let question = question.as_str();
    let src = format!("approval:{agent}:{hash}");
    if dry {
        return (format!("would open a ledger item (source {src}) and text the owner"), None);
    }
    let existing = open_item_exists(env, &src);
    let title = format!(
        "{agent} pane {pane} is blocked on a {kind} dialog the supervisor will not answer ({}): {}",
        one_line(reason, 120),
        one_line(question, 110)
    );
    let (lid, note) = match &existing {
        Some(id) => (Some(id.clone()), format!("ledger {id} (already open)")),
        None if env.ledger_script.is_none() => (None, "no ledger configured".to_string()),
        None => match ledger_add(env, &title, &src) {
            Ok(id) => (Some(id.clone()), format!("ledger {id}")),
            Err(e) => (None, format!("ledger failed: {}", one_line(&e, 80))),
        },
    };
    let txt = throttled_text(
        env,
        agent,
        &format!(
            "herdr-declare approvals: {agent} is waiting on you ({kind} dialog, {}). Not answered: {}. Pane {pane}.",
            one_line(question, 70),
            one_line(reason, 90)
        ),
        false,
    );
    (format!("{note}, {txt}"), lid)
}

/// An atomic per-dialog marker (`O_EXCL`): two hooks racing on the same dialog open one ledger item.
/// A marker older than the item's 15 minute due time is stale and is taken over.
fn claim_marker(env: &Env, agent: &str, hash: &str) -> bool {
    let _ = std::fs::create_dir_all(&env.state_dir);
    let m = env.state_dir.join(format!("esc-{agent}-{hash}"));
    for _ in 0..2 {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&m) {
            Ok(_) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let age = std::fs::metadata(&m).and_then(|md| md.modified()).ok().and_then(|t| t.elapsed().ok());
                if age.is_some_and(|a| a.as_secs() > 900) {
                    let _ = std::fs::remove_file(&m);
                    continue;
                }
                return false;
            }
            Err(_) => return true, // cannot write markers: fall back to the ledger check alone
        }
    }
    false
}

/// Hook path: the same item and text, spawned detached (the hook never waits for Python or notify).
pub fn escalate_hook(env: &Env, agent: &str, pane: &str, tool: &str, question: &str, hash: &str, reason_code: &str) {
    let question = redact(question);
    let question = question.as_str();
    let src = format!("approval:{agent}:{hash}");
    if claim_marker(env, agent, hash) && open_item_exists(env, &src).is_none() {
        let title = format!(
            "{agent} pane {pane} asked for a {tool} call the policy will not approve ({reason_code}): {}",
            one_line(question, 110)
        );
        if let Some(argv) = ledger_args(env, &title, &src) {
            spawn_detached(&argv);
        }
    }
    throttled_text(
        env,
        agent,
        &format!(
            "herdr-declare approvals: {agent} is waiting on you ({tool} call, {}). Not answered: {reason_code}. Pane {pane}.",
            one_line(question, 70)
        ),
        true,
    );
}
