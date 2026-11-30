//! 6.2 step 5: per-transition work. One in-flight job per agent; a newer transition for the same agent
//! replaces a queued one (supersede).
use crate::config::RunnerConfig;
use crate::rlog::RunnerLog;
use hd_herdr::{AgentStatus, Client, MetadataReport};
use hd_manifest as hm;
use hd_plan::{lock_apply, OutMode, Supervisor};
use hd_policy::{handle_blocked, read_skill, screen_targets, Env, Run};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct Transition {
    pub agent: String,
    pub pane_id: String,
    pub status: AgentStatus,
    /// `event`, `synthesized` (found by a re-snapshot) or `initial` (first sight of the pane).
    pub origin: &'static str,
}

#[derive(Default)]
struct Slot {
    running: bool,
    pending: Option<Transition>,
}

pub struct Shared {
    pub rc: RunnerConfig,
    pub client: Client,
    pub log: RunnerLog,
    slots: Mutex<HashMap<String, Slot>>,
    last_seq: AtomicI64,
    notified: Mutex<HashMap<String, String>>,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

impl Shared {
    pub fn new(rc: RunnerConfig, client: Client, log: RunnerLog) -> Arc<Shared> {
        Arc::new(Shared {
            rc,
            client,
            log,
            slots: Mutex::new(HashMap::new()),
            last_seq: AtomicI64::new(0),
            notified: Mutex::new(HashMap::new()),
        })
    }

    /// Epoch milliseconds, strictly increasing: herdr drops a seq at or below the last accepted one.
    fn next_seq(&self) -> i64 {
        let now = now_ms();
        let prev = self.last_seq.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |p| Some(now.max(p + 1)));
        now.max(prev.unwrap_or_else(|p| p) + 1)
    }

    fn load_all(&self) -> Result<(hm::Config, hm::Manifest), String> {
        let p = &self.rc.config_path;
        let m = hm::read_manifest(p).map_err(|e| e.to_string())?;
        let c = hm::load(Some(p)).map_err(|e| e.to_string())?;
        Ok((c, m))
    }
}

/// Queue or start the work for one transition.
pub fn dispatch(sh: &Arc<Shared>, t: Transition) {
    let mut slots = sh.slots.lock().unwrap_or_else(|e| e.into_inner());
    let slot = slots.entry(t.agent.clone()).or_default();
    if slot.running {
        if let Some(old) = slot.pending.replace(t.clone()) {
            sh.log.msg(&format!("dispatch {}: {} superseded by {}", t.agent, old.status, t.status));
        }
        return;
    }
    slot.running = true;
    drop(slots);
    let sh = Arc::clone(sh);
    std::thread::spawn(move || {
        let mut cur = t;
        loop {
            process(&sh, &cur);
            let mut slots = sh.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = slots.entry(cur.agent.clone()).or_default();
            match slot.pending.take() {
                Some(next) => cur = next,
                None => {
                    slot.running = false;
                    return;
                }
            }
        }
    });
}

fn process(sh: &Shared, t: &Transition) {
    sh.log.msg(&format!("dispatch {} {} ({})", t.agent, t.status, t.origin));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match t.status {
        AgentStatus::Blocked => blocked(sh, t),
        AgentStatus::Idle | AgentStatus::Done => loops(sh, t),
        _ => {}
    }));
    if res.is_err() {
        sh.log.msg(&format!("dispatch {}: handler panicked", t.agent));
    }
    badge(sh, t);
}

/// `{outcome, hash, ledger_id}` from approvals-state/<agent>.json.
fn approval_state(sh: &Shared, agent: &str) -> Option<(String, String, Option<String>)> {
    let text = std::fs::read_to_string(sh.rc.approval_state_file(agent)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(String::from);
    Some((s("outcome").unwrap_or_default(), s("hash").unwrap_or_default(), s("ledger_id")))
}

fn blocked(sh: &Shared, t: &Transition) {
    let agent = &t.agent;
    let engine = sh.rc.engine("approvals");
    if engine != "rust" {
        sh.log.msg(&format!("blocked {agent}: ENGINE approvals={engine}, badge only"));
        return;
    }
    let (cfg, manifest) = match sh.load_all() {
        Ok(x) => x,
        Err(e) => {
            sh.log.msg(&format!("blocked {agent}: manifest unreadable, nothing done: {}", e.lines().next().unwrap_or("")));
            return;
        }
    };
    let Some((_, mode)) = screen_targets(&manifest, Some(agent)).into_iter().next() else {
        sh.log.msg(&format!("blocked {agent}: no policy with screen != off, nothing done"));
        return;
    };
    let sup = manifest.agents().into_iter().find(|a| a.builtin);
    if !sup.as_ref().is_some_and(|s| s.spec.get("enabled").and_then(Value::as_bool) != Some(false)) {
        sh.log.msg(&format!("blocked {agent}: built-in supervisor missing or disabled, nothing done"));
        return;
    }
    let (skill, spec) = match read_skill(&manifest) {
        Ok(x) => x,
        Err(e) => {
            sh.log.msg(&format!("blocked {agent}: {e}, nothing done"));
            return;
        }
    };
    let model = spec.get("model").and_then(Value::as_str).unwrap_or("sonnet").to_string();
    let env = Env::from_config(&cfg);
    let _ = std::fs::create_dir_all(&env.state_dir);
    // one engine per agent at a time: the sweep holds the same lock around its own handle
    let lock = std::fs::OpenOptions::new().create(true).append(true).open(env.state_dir.join(format!("{agent}.lock"))).ok();
    if let Some(f) = &lock {
        if f.try_lock().is_err() {
            sh.log.msg(&format!("blocked {agent}: another approver holds the lock, skipped"));
            return;
        }
    }
    let run = Run { env: &env, client: &sh.client, skill: &skill, model: &model };
    let mut lines: Vec<String> = Vec::new();
    let mut out = |s: &str| lines.push(s.to_string());
    handle_blocked(&run, agent, None, mode, false, &mut out);
    for l in &lines {
        sh.log.msg(&format!("blocked {agent} mode={mode:?}: {l}"));
    }
    drop(lock);
    let reason = lines.iter().rev().find(|l| l.contains(" escalated (")).and_then(|l| l.split_once("reason=")).map(|(_, r)| r.to_string());
    notify_escalation(sh, agent, reason.as_deref());
}

fn notify_escalation(sh: &Shared, agent: &str, reason: Option<&str>) {
    let st = approval_state(sh, agent);
    let mut seen = sh.notified.lock().unwrap_or_else(|e| e.into_inner());
    match st {
        Some((outcome, hash, lid)) if outcome == "escalated" => {
            if seen.get(agent) == Some(&hash) {
                return;
            }
            seen.insert(agent.to_string(), hash);
            let title = sh.rc.notify_title.replace("{agent}", agent);
            let mut body = reason.map_or_else(|| "an approval dialog needs an answer".to_string(), |r| format!("approval dialog: {r}"));
            if let Some(l) = lid.filter(|l| !l.is_empty()) {
                body.push_str(&format!(" (ledger item {l})"));
            }
            match sh.client.notification_show(&title, Some(&body)) {
                Ok(()) => sh.log.msg(&format!("notify {agent}: {title}")),
                Err(e) => sh.log.msg(&format!("notify {agent} failed: {e}")),
            }
        }
        _ => {
            seen.remove(agent);
        }
    }
}

fn loops(sh: &Shared, t: &Transition) {
    let agent = &t.agent;
    // non-blocking, but ride out a collision with our own sibling worker (they take it for seconds at most)
    let mut got = lock_apply(&sh.rc.state_json);
    for _ in 0..3 {
        if !matches!(got, Ok(None)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        got = lock_apply(&sh.rc.state_json);
    }
    let lock = match got {
        Ok(Some(f)) => f,
        Ok(None) => {
            sh.log.msg(&format!("loops {agent}: state lock busy, skipped (the next apply covers it)"));
            return;
        }
        Err(e) => {
            sh.log.msg(&format!("loops {agent}: cannot take the state lock: {e}"));
            return;
        }
    };
    let (cfg, _) = match sh.load_all() {
        Ok(x) => x,
        Err(e) => {
            sh.log.msg(&format!("loops {agent}: manifest unreadable, nothing done: {}", e.lines().next().unwrap_or("")));
            return;
        }
    };
    let mut sup = Supervisor::new(&cfg.raw, sh.client.clone(), false);
    sup.out_mode = OutMode::Silent;
    sup.run_loops_for(agent);
    drop(sup);
    drop(lock);
    sh.log.msg(&format!("loops {agent}: run_loops_for done"));
}

fn badge(sh: &Shared, t: &Transition) {
    let escalated = approval_state(sh, &t.agent).is_some_and(|(o, _, _)| o == "escalated");
    let mut rep = MetadataReport {
        pane_id: t.pane_id.clone(),
        source: sh.rc.badge_source.clone(),
        seq: Some(sh.next_seq()),
        ..Default::default()
    };
    if escalated {
        rep.state_labels = json!({ sh.rc.badge_key.clone(): sh.rc.badge_value.clone() }).as_object().cloned().unwrap_or_default();
    } else {
        rep.clear_state_labels = true;
    }
    if let Err(e) = sh.client.pane_report_metadata(&rep) {
        sh.log.msg(&format!("badge {} failed: {e}", t.agent));
    }
}
