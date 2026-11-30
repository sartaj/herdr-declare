//! Screen fallback: approver.py `read_tail`, `apply_answer`, `handle`, `check` and the sweep `main`,
//! with the fingerprint refusal of contract 7.6.
use crate::dialog::{detect, Dialog};
use crate::env::{log_line, read_state, state_path, write_state, Env};
use crate::escalate::escalate_screen;
use crate::model::{decide, hard_limits, claude_bin, Action};
use crate::util::{one_line, run_cmd, splitlines};
use hd_herdr::{AgentStatus, Client};
use hd_manifest as hm;
use hm::Mode;
use serde_json::{json, Value};
use std::time::Duration;

pub const TAIL_LINES: usize = 60;
const SETTLE_TRIES: u32 = 12;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub hash: String,
    pub state_change_seq: u64,
    pub agent_revision: u64,
    pub local_event: u64,
}

fn now_str() -> String {
    hm::now_local().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub fn read_tail(client: &Client, pane: &str) -> Option<Vec<String>> {
    let r = client.pane_read(pane, "recent", TAIL_LINES as u32).ok()?;
    let lines = splitlines(&r.text);
    let from = lines.len().saturating_sub(TAIL_LINES);
    Some(lines[from..].to_vec())
}

/// The dialog episode is over: close the ledger item an escalation opened, drop the state file.
pub fn clear_state(env: &Env, agent: &str, dry: bool, out: &mut dyn FnMut(&str)) {
    let st = read_state(env, agent);
    if st.is_empty() {
        return;
    }
    if dry {
        out(&format!("(dry) {agent}: dialog gone, would clear episode {}", st.get("hash").map(crate::util::py_str).unwrap_or_default()));
        return;
    }
    if let (Some(lid), Some(script)) = (st.get("ledger_id").and_then(|l| l.as_str()), env.ledger_script.as_deref()) {
        let argv: Vec<String> = [
            env.python.as_str(), script, "close", lid, "--result",
            "dialog no longer blocking (answered by hand or gone)",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let _ = run_cmd(&argv, Duration::from_secs(30), None, None);
    }
    let _ = std::fs::remove_file(state_path(env, agent));
}

/// Re-read, confirm the dialog is unchanged (hash, status blocked, state_change_seq), send the digit,
/// confirm it went away. `(ok, why)`.
pub fn apply_answer(env: &Env, client: &Client, agent: &str, pane: &str, d: &Dialog, digit: &str, fp: &Fingerprint) -> (bool, String) {
    let changed = |what: &str| (false, format!("dialog changed before the keys were sent, aborted ({what})"));
    match client.agent_get(agent) {
        Ok(Some(info)) => {
            if info.agent_status != AgentStatus::Blocked {
                return changed("agent no longer blocked");
            }
            if info.state_change_seq != fp.state_change_seq {
                return changed("state_change_seq moved");
            }
            if info.revision != fp.agent_revision {
                let mut sink = |_: &str| {};
                log_line(
                    env, agent, &d.kind, "note",
                    &format!("revision moved ({} -> {}), same dialog and state_change_seq, continuing", fp.agent_revision, info.revision),
                    "", true, &mut sink,
                );
            }
        }
        _ => return changed("agent.get failed"),
    }
    let lines = read_tail(client, pane);
    let again = lines.as_deref().filter(|l| !l.is_empty()).and_then(detect);
    match again {
        Some(a) if a.hash == d.hash => {}
        _ => return changed("dialog hash"),
    }
    if let Err(e) = client.pane_send_keys(pane, &[digit]) {
        return (false, format!("send-keys failed: {}", one_line(&e.to_string(), 80)));
    }
    for _ in 0..SETTLE_TRIES {
        std::thread::sleep(Duration::from_millis(500));
        let lines = read_tail(client, pane);
        let now = lines.as_deref().filter(|l| !l.is_empty()).and_then(detect);
        if now.is_none_or(|n| n.hash != d.hash) {
            return (true, "dialog gone".into());
        }
    }
    (false, "dialog still open after the keys".into())
}

pub struct Run<'a> {
    pub env: &'a Env,
    pub client: &'a Client,
    pub skill: &'a str,
    pub model: &'a str,
}

/// approver.handle for one agent. `mode`: Off does nothing, Shadow decides and logs without keys,
/// ledger or text, Live answers. `dry` additionally writes nothing. `fp` is the fingerprint the caller
/// took when it saw the dialog (the sweep passes None and takes its own).
pub fn handle_blocked(run: &Run, agent: &str, fp: Option<Fingerprint>, mode: Mode, dry: bool, out: &mut dyn FnMut(&str)) {
    if mode == Mode::Off {
        return;
    }
    let (env, client) = (run.env, run.client);
    let shadow = mode == Mode::Shadow;
    let dry_like = dry || shadow;
    let prefix = if dry { "(dry) " } else if shadow { "(shadow) " } else { "" };
    let got = client.agent_get(agent);
    if got.is_err() {
        // a herdr hiccup is not "the dialog is gone": keep any open escalation as it is
        out(&format!("{agent}: herdr did not answer, nothing done"));
        return;
    }
    let info = got.ok().flatten();
    let status = info.as_ref().map(|i| i.agent_status);
    let Some(info) = info.filter(|i| i.agent_status == AgentStatus::Blocked) else {
        clear_state(env, agent, dry, out);
        out(&format!("{agent}: {}, nothing to do", status.map(|s| s.as_str().to_string()).unwrap_or_else(|| "not running".into())));
        return;
    };
    let pane = info.pane_id.clone();
    let lines = read_tail(client, &pane);
    let dlg = lines.as_deref().filter(|l| !l.is_empty()).and_then(detect);
    let Some(dlg) = dlg else {
        clear_state(env, agent, dry, out);
        out(&format!("{agent}: blocked but no dialog recognised, nothing to do"));
        return;
    };
    let fp = fp.unwrap_or(Fingerprint {
        hash: dlg.hash.clone(),
        state_change_seq: info.state_change_seq,
        agent_revision: info.revision,
        local_event: 0,
    });
    let st = read_state(env, agent);
    if st.get("hash").and_then(|h| h.as_str()) == Some(&dlg.hash)
        && !(st.get("outcome").and_then(|o| o.as_str()) == Some("shadow") && !shadow)
    {
        out(&format!(
            "{agent}: dialog {} already handled ({}), skipping",
            dlg.hash,
            st.get("outcome").map(crate::util::py_str).unwrap_or_else(|| "None".into())
        ));
        return;
    }
    if !st.is_empty() {
        clear_state(env, agent, dry, out); // a different dialog: the old episode is over
    }
    let limits = hard_limits(&env.root, agent);
    let (action, digit, label, mut reason) = decide(env, agent, &dlg, run.skill, run.model, limits.as_deref());
    let write = !dry;
    if action == Action::Answer {
        let digit = digit.unwrap_or_default();
        let label = label.unwrap_or_default();
        let dec = format!("answer keys={digit} option=\"{}\"", one_line(&label, 80));
        if dry_like {
            log_line(env, agent, &dlg.kind, &dec, &reason, prefix, write, out);
            if shadow {
                write_state(env, agent, &json!({"hash": dlg.hash, "outcome": "shadow", "at": now_str()}));
            }
            return;
        }
        let (ok, why) = apply_answer(env, client, agent, &pane, &dlg, &digit, &fp);
        if ok {
            log_line(
                env, agent, &dlg.kind, &format!("answered keys={digit} option=\"{}\"", one_line(&label, 80)), &reason, "", true, out,
            );
            write_state(env, agent, &json!({"hash": dlg.hash, "outcome": "answered", "at": now_str()}));
            return;
        }
        if why.starts_with("dialog changed") {
            log_line(env, agent, &dlg.kind, "aborted", &why, "", true, out);
            return; // no state: the next run sees whatever the dialog is now
        }
        reason = format!("answer failed: {why}");
    }
    let (done, lid) = escalate_screen(env, agent, &pane, &dlg.kind, &dlg.question, &dlg.hash, &reason, dry_like);
    log_line(env, agent, &dlg.kind, &format!("escalated ({done})"), &reason, prefix, write, out);
    if !dry {
        let outcome = if shadow { "shadow" } else { "escalated" };
        write_state(env, agent, &json!({"hash": dlg.hash, "outcome": outcome, "ledger_id": lid, "at": now_str()}));
    }
}

// ---- the sweep (approver.main) ------------------------------------------------------------------

/// Setup check for doctor: prints OK/FAIL lines; 1 on a FAIL.
pub fn check(env: &Env, targets: &[String], model: &str, strategy: &str) -> i32 {
    let mut bad = 0;
    let claude = claude_bin();
    let found = if claude.contains('/') {
        is_exec(&claude)
    } else {
        crate::util::extended_path().split(':').any(|d| is_exec(&format!("{d}/{claude}")))
    };
    if !found {
        bad += 1;
        println!("FAIL claude not on PATH ({claude})");
    }
    for n in targets {
        if hard_limits(&env.root, n).is_none() {
            bad += 1;
            println!("FAIL {n}: employees/{n}/CHARTER.md has no Hard limits section (every dialog would escalate)");
        }
    }
    if bad == 0 {
        println!("OK model={model} strategy={strategy} agents={}", targets.join(","));
    }
    if bad > 0 { 1 } else { 0 }
}

fn is_exec(p: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
}

/// `(agent, screen mode)` for every declared agent whose policy has `screen != off`.
pub fn screen_targets(m: &hm::Manifest, only: Option<&str>) -> Vec<(String, Mode)> {
    m.agents()
        .into_iter()
        .filter(|a| only.is_none_or(|o| o == a.name))
        .filter_map(|a| {
            let p = m.policy_for(a.approvals.as_deref()?)?;
            (p.screen != Mode::Off).then_some((a.name, p.screen))
        })
        .collect()
}

/// The supervisor skill text and the built-in's spec.
pub fn read_skill(m: &hm::Manifest) -> Result<(String, Value), String> {
    let sup = m.agents().into_iter().find(|a| a.builtin).map(|a| a.spec).unwrap_or(Value::Null);
    let name = sup.get("skill").and_then(|s| s.as_str()).unwrap_or("supervisor").to_string();
    let dir = m.declared_skills().shift_remove(&name);
    let path = dir
        .map(|d| d.join("SKILL.md"))
        .filter(|p| p.is_file())
        .or_else(|| Some(m.root.join(".claude").join("skills").join(&name).join("SKILL.md")).filter(|p| p.is_file()));
    let Some(path) = path else {
        return Err(format!("skill {name} has no SKILL.md"));
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("skill {name} has no SKILL.md ({e})"))?;
    Ok((text.replace("\r\n", "\n"), sup))
}

/// `approvals [--dry] [--agent N] [--check]`. Exit code as approver.main (0, or 2 on a bad config).
pub fn sweep(dry: bool, only: Option<&str>, check_only: bool) -> i32 {
    let cfg = match hm::load(None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return 2;
        }
    };
    let manifest = match hm::read_manifest(&cfg.raw.get("_path").and_then(|p| p.as_str()).map(std::path::PathBuf::from).unwrap_or_default()) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return 2;
        }
    };
    let env = Env::from_config(&cfg);
    let sup = manifest.agents().into_iter().find(|a| a.builtin);
    let targets = screen_targets(&manifest, only);
    let enabled = sup.as_ref().is_some_and(|s| s.spec.get("enabled").and_then(|e| e.as_bool()) != Some(false));
    if sup.is_none() || !enabled || targets.is_empty() {
        println!("approver: nothing to do (no built-in supervisor, it is disabled, or no agent has approvals: all)");
        return 0;
    }
    let (skill, spec) = match read_skill(&manifest) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return 2;
        }
    };
    let model = spec.get("model").and_then(|m| m.as_str()).unwrap_or("sonnet").to_string();
    if check_only {
        let names: Vec<String> = targets.iter().map(|t| t.0.clone()).collect();
        let strategy = spec.get("strategy").and_then(|s| s.as_str()).unwrap_or("None");
        return check(&env, &names, &model, strategy);
    }
    let client = Client::new();
    let run = Run { env: &env, client: &client, skill: &skill, model: &model };
    let mut out = |s: &str| println!("{s}");
    for (name, mode) in targets {
        // one engine per agent at a time: the runner holds the same lock around its own handle
        let _ = std::fs::create_dir_all(&env.state_dir);
        let lock = std::fs::OpenOptions::new().create(true).append(true).open(env.state_dir.join(format!("{name}.lock")));
        let guard = lock.ok();
        if let Some(f) = &guard {
            if f.try_lock().is_err() {
                out(&format!("{name}: another approver is handling this agent, skipped"));
                continue;
            }
        }
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_blocked(&run, &name, None, mode, dry, &mut out);
        }));
        if r.is_err() {
            log_line(&env, &name, "?", "error", "panic in handle", if dry { "(dry) " } else { "" }, !dry, &mut out);
        }
    }
    0
}
