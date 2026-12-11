//! Keep-alive supervisor: port of the original supervisor script. Same log line format, same marker files,
//! same prompts. Dry mode writes `supervise-dry.log` and never touches markers.
use crate::util::*;
use hd_herdr::Client;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

pub const DISABLED_PAUSE_PROMPT: &str = "[herdr-declare] Your loop is turned off in the herdr-declare manifest. Finish the current unit, set the first status: line of state.md to 'stopped: disabled in config', and do not schedule another wake.";
/// The CLI drops recurring jobs 30 days after creation, so replace them a few days early.
const LOOP_REINSTALL_AFTER: i64 = 25 * 86400;
const LOOP_JOB_LIFE: i64 = 30 * 86400;
const LOOP_IDLE: [&str; 2] = ["idle", "done"];
const PLAN_TAIL_LINES: usize = 40;

/// Where `out` lines go: stdout, a buffer (plan shows them indented), or nowhere.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutMode {
    Print,
    Collect,
    Silent,
}

pub struct Supervisor<'a> {
    pub cfg: &'a Value,
    g: &'a Value,
    pub run: Box<dyn Runner + 'a>,
    pub client: Client,
    pub now: i64,
    pub dry: bool,
    pub out_mode: OutMode,
    pub lines: Vec<String>,
    employees_dir: String,
    log_file: String,
    log_dir: String,
    pub sup: String,
    dry_log_file: String,
    notify: String,
    emp_script: String,
    loop_prompt: String,
    pub coceo: Option<String>,
    /// The manifest's `intercom:` block when on: prompts aimed at a front agent go to the inbox instead of being typed.
    pub intercom: Option<hd_queue::Intercom>,
    prompts_sent: u32,
    pub messaged: BTreeSet<String>,
    /// Employees whose rename is pending or failed: never started, restarted or stopped under the new name.
    pub skip: BTreeSet<String>,
    /// `{new name: [old names]}` from the manifest: an employee is not started while an old-name session is live.
    pub renamed_from: std::collections::BTreeMap<String, Vec<String>>,
    pub sleep: Box<dyn Fn(u64) + 'a>,
}

/// The `intercom:` block of the manifest this config came from (`_path`), when it is on.
fn intercom_of(cfg: &Value) -> Option<hd_queue::Intercom> {
    let d = hd_manifest::read_manifest(Path::new(gs(cfg, "_path")?)).ok()?.intercom();
    d.enabled.then(|| hd_queue::Intercom {
        enabled: true,
        path: d.path,
        front: d.front,
        liaison: d.liaison,
        direct: d.direct,
        notify: d.notify,
    })
}

fn is_enabled(v: &Value) -> bool {
    get_truthy(v, "enabled", true)
}

fn loop_prompt_from(path: &str) -> String {
    let re = regex::Regex::new(r#"^LOOP_PROMPT="(.*)"$"#).expect("static regex");
    if let Some(text) = read_text(path) {
        for line in text.split('\n') {
            if let Some(c) = re.captures(line) {
                return c[1].to_string();
            }
        }
    }
    String::new()
}

fn trunc(s: &str) -> String {
    s.replace('\n', " ").chars().take(300).collect()
}

fn in_hours(hour: i64, rng: &Value) -> bool {
    let a = rng.get(0).and_then(Value::as_i64).unwrap_or(0);
    let b = rng.get(1).and_then(Value::as_i64).unwrap_or(0);
    if a <= b { a <= hour && hour < b } else { hour >= a || hour < b }
}

/// `(status, session id, why not)` of a loop target.
struct LoopTarget {
    st: String,
    sess: String,
    why: Option<String>,
}

/// The state of a loop marker file.
enum LoopMarker {
    Missing,
    Unreadable,
    Ok { session: String, every: Value, skill: Value, ts: i64 },
}

/// Rule-matching context for one employee.
struct Ctx {
    name: String,
    st: String,
    line: String,
    file: String,
    smt: i64,
    short: String,
    tail: Option<String>,
}

impl<'a> Supervisor<'a> {
    pub fn new(cfg: &'a Value, client: Client, dry: bool) -> Self {
        let g = &cfg["supervisor"];
        let employees_dir = expand_user(gs(&cfg["relay"], "employees_dir").unwrap_or(""));
        let log_file = gs(&cfg["globals"], "supervise_log").unwrap_or("").to_string();
        let log_dir = Path::new(&log_file).parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let sup = format!("{log_dir}/supervise-state");
        // `runtime.globals.employees_script` (or ORCH_EMPLOYEES_SH, resolved in config load): the script that
        // starts an agent session. Unset means the supervisor never restarts a session itself.
        let emp_script = gs(&cfg["globals"], "employees_script").unwrap_or("").to_string();
        if !dry {
            let _ = std::fs::create_dir_all(&sup);
        }
        Supervisor {
            cfg,
            g,
            run: Box::new(ProcRunner::default()),
            client,
            now: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
            dry,
            out_mode: OutMode::Print,
            lines: Vec::new(),
            employees_dir,
            dry_log_file: format!("{log_dir}/supervise-dry.log"),
            notify: gs(&cfg["globals"], "notify").unwrap_or("").to_string(),
            loop_prompt: loop_prompt_from(&emp_script),
            emp_script,
            log_file,
            log_dir,
            sup,
            coceo: None,
            intercom: intercom_of(cfg),
            prompts_sent: 0,
            messaged: BTreeSet::new(),
            skip: BTreeSet::new(),
            renamed_from: std::collections::BTreeMap::new(),
            sleep: Box::new(|s| std::thread::sleep(Duration::from_secs(s))),
        }
    }

    pub fn g(&self) -> &'a Value {
        self.g
    }

    pub fn emit(&mut self, s: &str) {
        match self.out_mode {
            OutMode::Print => outln(s),
            OutMode::Collect => self.lines.push(s.to_string()),
            OutMode::Silent => {}
        }
    }

    fn employees(&self) -> Vec<&'a Value> {
        let cfg: &'a Value = self.cfg;
        cfg["agent"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|a| gs(a, "role") == Some("employee") && a.get("supervised") != Some(&Value::Bool(false)))
                    .collect()
            })
            .unwrap_or_default()
    }

    // ---- logging / state files ----
    pub fn log(&mut self, name: &str, msg: &str, rule: &str) {
        let line = format!("{} {name} {msg} [rule={rule}]", local(self.now).format("%Y-%m-%d %H:%M:%S"));
        self.emit(&line);
        let path = if self.dry { &self.dry_log_file } else { &self.log_file };
        let _ = std::fs::create_dir_all(&self.log_dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }

    pub fn mtime(&self, path: &str) -> i64 {
        mtime(path)
    }

    /// First whitespace token of a marker as an int, else 0.
    pub fn readf(&self, path: &str) -> i64 {
        read_marker(path).and_then(|s| s.split_whitespace().next().and_then(|t| t.parse::<i64>().ok())).unwrap_or(0)
    }

    fn touch(&self, path: &str) {
        if self.dry {
            return;
        }
        if let Ok(f) = std::fs::File::create(path) {
            let t = std::time::UNIX_EPOCH + Duration::from_secs(self.now.max(0) as u64);
            let _ = f.set_modified(t);
        }
    }

    fn write(&self, path: &str, text: &str) {
        if !self.dry {
            write_marker(path, text);
        }
    }

    // ---- herdr ----
    /// The agent record (`herdr agent get`), None when herdr does not know it.
    pub fn agent(&self, name: &str) -> Option<Value> {
        match self.client.call("agent.get", json!({"target": name})) {
            Ok(r) => Some(r.get("agent").cloned().unwrap_or_else(|| json!({}))),
            Err(_) => None,
        }
    }

    /// Is a session registered under `name`? Err on a transport error (not the same as "not found").
    pub fn live(&self, name: &str) -> Result<bool, String> {
        match self.client.agent_get(name) {
            Ok(a) => Ok(a.is_some()),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Why `new` must not be started or restarted this run: a renamed_from source may still be alive (or unknowable).
    pub fn rename_blocked(&self, new: &str) -> Option<String> {
        for old in self.renamed_from.get(new).into_iter().flatten() {
            match self.live(old) {
                Ok(true) => return Some(format!("old name {old} still has a live session")),
                Err(e) => return Some(format!("cannot tell whether old name {old} is live ({e})")),
                Ok(false) => {}
            }
        }
        None
    }

    pub fn status(&self, name: &str) -> String {
        match self.agent(name) {
            None => "not running".into(),
            Some(a) => gs(&a, "agent_status").filter(|s| !s.is_empty()).unwrap_or("not running").to_string(),
        }
    }

    pub fn tail(&self, name: &str, n: usize) -> String {
        match self.client.agent_read(name, "recent", None) {
            Ok(text) => {
                let lines = py_splitlines(&text);
                let from = lines.len().saturating_sub(n);
                lines[from..].join("\n")
            }
            Err(_) => String::new(),
        }
    }

    pub fn prompt(&mut self, name: &str, text: &str) -> bool {
        self.prompt_as("supervisor", name, text, true)
    }

    /// A human types into a front agent, so with the intercom on it is never typed into: the text goes to the inbox from
    /// `from` (through the liaison when `routed`), and the agent's hooks hand it over. Anyone else is prompted as before.
    pub fn prompt_as(&mut self, from: &str, name: &str, text: &str, routed: bool) -> bool {
        if let Some(ic) = self.intercom.as_ref().filter(|i| i.enabled && i.is_front(name)) {
            let sent = if routed {
                ic.send(&self.client, from, name, None, text).map(|_| ())
            } else {
                ic.store().send(from, name, None, None, text).map(|m| {
                    ic.deliver_new(&self.client, &m);
                })
            };
            if sent.is_ok() {
                self.messaged.insert(name.to_string());
            }
            return sent.is_ok();
        }
        let ok = self.client.agent_prompt(name, text).is_ok();
        if ok {
            self.messaged.insert(name.to_string());
        }
        ok
    }

    pub fn find_coceo(&self) -> Option<String> {
        let names: Vec<&str> = self.g["coceo_names"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        for c in names {
            if self.agent(c).is_some() {
                return Some(c.to_string());
            }
        }
        let re = gs(self.g, "coceo_regex").unwrap_or("");
        if let Ok(list) = self.client.call("agent.list", json!({})) {
            for a in list.get("agents").and_then(Value::as_array).into_iter().flatten() {
                if re_search(re, gs(a, "name").unwrap_or(""), true) {
                    return gs(a, "name").map(String::from);
                }
            }
        }
        None
    }

    // ---- alerts ----
    pub fn alert(&mut self, key: &str, text: &str) {
        if self.dry {
            self.emit(&format!("  (dry) would text: {text}"));
            return;
        }
        let m = format!("{}/notify-{key}", self.sup);
        if self.now - self.mtime(&m) < gi(self.g, "notify_gap").unwrap_or(0) {
            return;
        }
        self.touch(&m);
        let argv = vec![self.notify.clone(), text.to_string()];
        if self.run.run(&argv, None).0 != 0 {
            self.log(key, "notify.sh failed", "alert");
        }
    }

    /// End a claude session: esc, then C-c C-c twice. True when the agent is gone from herdr afterwards.
    pub fn stop_session(&mut self, n: &str) -> bool {
        let _ = self.client.agent_send_keys(n, &["esc"]);
        (self.sleep)(1);
        let _ = self.client.agent_send_keys(n, &["C-c", "C-c"]);
        (self.sleep)(3);
        if self.agent(n).is_some() {
            let _ = self.client.agent_send_keys(n, &["C-c", "C-c"]);
            (self.sleep)(3);
        }
        self.agent(n).is_none()
    }

    fn restart(&mut self, n: &str) -> bool {
        let old = self.agent(n);
        let oldtab = old.as_ref().and_then(|o| gs(o, "tab_id")).unwrap_or("").to_string();
        let pane = old.as_ref().and_then(|o| gs(o, "pane_id")).unwrap_or("").to_string();
        if !pane.is_empty() && !self.stop_session(n) {
            return false;
        }
        let env = vec![("EMP_PROMPT".to_string(), gs(self.g, "resume_prompt").unwrap_or("").to_string())];
        if self.emp_script.is_empty() {
            self.log(n, "restart skipped: no runtime.globals.employees_script", "restart");
            return false;
        }
        let argv = vec![self.emp_script.clone(), "start".to_string(), n.to_string()];
        if self.run.run(&argv, Some(&env)).0 != 0 {
            return false;
        }
        self.messaged.insert(n.to_string());
        let new = self.agent(n);
        let newtab = new.as_ref().and_then(|o| gs(o, "tab_id")).unwrap_or("").to_string();
        if !oldtab.is_empty() && oldtab != newtab {
            let _ = self.client.tab_close(&oldtab);
        }
        true
    }

    // ---- employees ----
    /// The worktree of branch `emp/<name>` (`git worktree list --porcelain` in the repo root, same rule as declare).
    fn employee_worktree(&self, n: &str) -> Option<String> {
        let root = gs(self.cfg, "_repo_root").unwrap_or("");
        let argv: Vec<String> = ["git", "-C", root, "worktree", "list", "--porcelain"].iter().map(|s| s.to_string()).collect();
        let (rc, out) = self.run.run(&argv, None);
        if rc != 0 {
            return None;
        }
        let want = format!("branch refs/heads/emp/{n}");
        let mut path: Option<String> = None;
        for line in py_splitlines(&out) {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(p.to_string());
            } else if line == want {
                return path;
            }
        }
        None
    }

    /// After a host restart a session can come back alive in its pane without its herdr name. When exactly one
    /// unnamed agent runs in the employee's worktree, give it the name back instead of restarting it.
    fn adopt_unnamed(&mut self, n: &str) {
        let Some(wt) = self.employee_worktree(n) else { return };
        let Ok(list) = self.client.agent_list() else { return };
        // Canonicalize so a symlinked or /private-prefixed cwd still matches; fall back to the string.
        let norm = |p: &str| {
            let t = p.trim_end_matches('/');
            std::fs::canonicalize(t).map(|c| c.to_string_lossy().into_owned()).unwrap_or_else(|_| t.to_string())
        };
        let wt = norm(&wt);
        let hits: Vec<String> = list
            .iter()
            .filter(|a| a.name.as_deref().is_none_or(|s| s.trim().is_empty()))
            .filter(|a| [&a.cwd, &a.foreground_cwd].iter().any(|c| c.as_deref().is_some_and(|c| norm(c) == wt)))
            .map(|a| a.pane_id.clone())
            .collect();
        match hits.as_slice() {
            [] => {}
            [pane] if self.dry => self.log(n, &format!("would adopt unnamed agent in {pane} (rename), not restart"), "adopt.unnamed"),
            [pane] => match self.client.agent_rename(pane, n) {
                Ok(()) => self.log(n, &format!("adopted unnamed agent in {pane} (renamed), not restarted"), "adopt.unnamed"),
                Err(e) => self.log(n, &format!("adopt of unnamed agent in {pane} failed: {e}"), "adopt.unnamed"),
            },
            many => self.log(n, &format!("{} unnamed agents in {wt} ({}), not adopting", many.len(), many.join(", ")), "adopt.unnamed"),
        }
    }

    fn state_line(&self, path: &str) -> String {
        // Charters put "fully blocked on: ..." on line 1 (no "status:" label); return it whole so rules can
        // match it. Otherwise the first "status:" line, without the label.
        let Some(text) = read_text(path) else { return String::new() };
        let mut lines = text.split('\n');
        let first = lines.next().unwrap_or("");
        if re_search(r"^fully blocked on:", first, true) {
            return first.to_string();
        }
        let re = regex::Regex::new(r"^status: *(.*)").expect("static regex");
        let all: Vec<&str> = text.split('\n').collect();
        // a trailing empty element after the last newline is not a line
        let n = if all.last() == Some(&"") { all.len() - 1 } else { all.len() };
        for line in &all[..n] {
            if let Some(c) = re.captures(line) {
                return c[1].to_string();
            }
        }
        String::new()
    }

    fn match_rule(&self, rule: &Value, ctx: &mut Ctx) -> bool {
        if let Some(h) = rule.get("herdr") {
            let mut ok = false;
            for x in h.as_array().into_iter().flatten().filter_map(Value::as_str) {
                if x == ctx.st || (x == "running" && ctx.st != "not running") {
                    ok = true;
                }
            }
            if !ok {
                return false;
            }
        }
        if let Some(p) = rule.get("state").and_then(Value::as_str) {
            if !re_search(p, &ctx.line, false) {
                return false;
            }
        }
        if let Some(p) = rule.get("output").and_then(Value::as_str) {
            if ctx.st == "not running" {
                return false;
            }
            if ctx.tail.is_none() {
                let n = gi(self.g, "login_tail_lines").unwrap_or(8) as usize;
                ctx.tail = Some(self.tail(&ctx.name, n));
            }
            if !re_search(p, ctx.tail.as_deref().unwrap_or(""), true) {
                return false;
            }
        }
        if let Some(tiers) = rule.get("budget_tier") {
            let tier = self.budget_tier_of(&ctx.name);
            let hit = tier.is_some_and(|t| tiers.as_array().into_iter().flatten().filter_map(Value::as_str).any(|x| x == t));
            if !hit {
                return false;
            }
        }
        true
    }

    /// The `tier` string recorded for `name` in the budget state file (`globals.budget_state_file`).
    /// None when the file is missing or invalid, the name is absent, or its entry is not an object with a string tier.
    fn budget_tier_of(&self, name: &str) -> Option<String> {
        if name.starts_with('_') {
            return None;
        }
        let path = expand_user(gs(&self.cfg["globals"], "budget_state_file").unwrap_or("~/.herdr-vm/budget-state.json"));
        let v: Value = serde_json::from_str(&read_text(&path)?).ok()?;
        v.get(name)?.as_object()?.get("tier")?.as_str().map(String::from)
    }

    /// True when `name` has a plan marker (plan.py) and its pane shows the plan dialog.
    fn plan_pending(&self, name: &str) -> bool {
        let dir = gs(&self.cfg["plans"], "marker_dir").unwrap_or("");
        let path = format!("{dir}/plan-{name}");
        let Some(s) = read_marker(&path).filter(|s| !s.is_empty()) else { return false };
        let Ok(d) = serde_json::from_str::<Value>(&s) else { return false };
        if !d.is_object() || !d.get("by").is_some_and(truthy) {
            return false;
        }
        let re = regex::Regex::new(r"(?i)Ready to code\?|Would you like to proceed\?").expect("static regex");
        re.is_match(&self.tail(name, PLAN_TAIL_LINES))
    }

    pub fn run_employee(&mut self, emp: &Value) -> String {
        let n = gs(emp, "name").unwrap_or("").to_string();
        if self.plan_pending(&n) {
            self.log(&n, "skip plan-pending", "plan.pending");
            return "plan.pending".into();
        }
        let tmpl = gs(emp, "state_file").unwrap_or("{employees_dir}/{name}/state.md");
        let f = expand_user(&py_format(tmpl, &[("employees_dir", &self.employees_dir), ("name", &n)]));
        let line = self.state_line(&f);
        if emp.get("enabled") != Some(&Value::Bool(false)) && self.agent(&n).is_none() {
            self.adopt_unnamed(&n);
        }
        let st = self.status(&n);
        if emp.get("enabled") == Some(&Value::Bool(false)) {
            let role = gs(emp, "role").unwrap_or("").to_string();
            let unsup = emp.get("supervised") == Some(&Value::Bool(false));
            self.run_disabled(&n, &role, unsup, &st, "enabled.off", None);
            return "enabled.off".into();
        }
        self.clear_disabled_markers(&n);
        let mut ctx = Ctx {
            name: n.clone(),
            st: st.clone(),
            line: line.clone(),
            file: f.clone(),
            smt: self.mtime(&f),
            short: line.chars().take(60).collect(),
            tail: None,
        };
        let cfg: &'a Value = self.cfg;
        for rule in cfg["rule"].as_array().into_iter().flatten() {
            if self.match_rule(rule, &mut ctx) {
                let act = match gs(rule, "action").unwrap_or("") {
                    "leave" => gs(rule, "note").unwrap_or("left alone").to_string(),
                    "alert" => self.act_alert(rule, &ctx),
                    "restart" => self.act_restart(rule, &ctx),
                    "rearm" => self.act_rearm(rule, &ctx),
                    "route_proposal" => self.act_route_proposal(rule, &ctx),
                    _ => String::new(),
                };
                let rid = gs(rule, "id").unwrap_or("").to_string();
                self.log(&n, &format!("herdr={st} status=\"{}\" -> {act}", ctx.short), &rid);
                return rid;
            }
        }
        self.log(&n, &format!("herdr={st} status=\"{}\" -> no rule matched", ctx.short), "none");
        "none".into()
    }

    // ---- enabled = false: the employee's loop should be off ----
    pub fn clear_disabled_markers(&self, n: &str) {
        let pm = format!("{}/{n}.disabled-pause", self.sup);
        if !self.dry && Path::new(&pm).exists() {
            let _ = std::fs::remove_file(&pm);
        }
    }

    /// enabled = false: skip every rule, log one line, then apply keepalive.disabled_action. `rid` is the rule id
    /// on the log lines; `action` overrides disabled_action (declare forces "stop").
    pub fn run_disabled(&mut self, n: &str, role: &str, unsupervised: bool, st: &str, rid: &str, action: Option<&str>) {
        let action = action.or_else(|| gs(self.g, "disabled_action")).unwrap_or("log").to_string();
        let grace = gi(self.g, "disabled_stop_grace_min").unwrap_or(15) * 60;
        let pm = format!("{}/{n}.disabled-pause", self.sup);
        let base = format!("herdr={st} disabled in config (disabled_action={action})");
        let in_names = self.g["coceo_names"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(n)));
        let guard = role != "employee" || unsupervised || in_names || self.coceo.as_deref() == Some(n);
        if st == "not running" {
            self.clear_disabled_markers(n); // next episode starts clean
            self.log(n, &format!("{base}, not running, nothing to do"), rid);
            return;
        }
        if action == "none" || guard {
            self.log(n, &format!("{base}, rules skipped"), rid);
            return;
        }
        let t0 = self.readf(&pm);
        if action == "log" {
            let mut msg = if t0 == 0 { "would send pause" } else { "pause already sent" }.to_string();
            if t0 == 0 {
                msg += &format!(", then would stop after {} min if idle/done", grace / 60);
            }
            self.log(n, &format!("{base}, {msg} (log only)"), rid);
            return;
        }
        if t0 == 0 {
            let prompt = gs(self.g, "disabled_pause_prompt").unwrap_or(DISABLED_PAUSE_PROMPT).to_string();
            if self.dry {
                self.log(n, &format!("{base}, would send pause"), rid);
            } else if self.prompt(n, &prompt) {
                self.write(&pm, &self.now.to_string());
                self.log(n, &format!("{base}, pause sent"), rid);
            } else {
                self.log(n, &format!("{base}, pause prompt FAILED"), rid);
            }
            return;
        }
        if action == "pause" {
            self.log(n, &format!("{base}, pause sent earlier"), rid);
            return;
        }
        // action == "stop"
        let wait = grace - (self.now - t0);
        if wait > 0 {
            self.log(n, &format!("{base}, grace {wait}s left before stop"), rid);
        } else if st != "idle" && st != "done" {
            self.log(n, &format!("{base}, grace over, not stopping while {st}"), rid);
        } else if self.dry {
            self.log(n, &format!("{base}, would stop"), rid);
        } else if self.stop_session(n) {
            self.log(n, &format!("{base}, session stopped"), rid);
        } else {
            self.log(n, &format!("{base}, stop FAILED (still registered)"), rid);
        }
    }

    fn fmt_name(text: &str, ctx: &Ctx) -> String {
        text.replace("{name}", &ctx.name)
    }

    fn act_alert(&mut self, rule: &Value, ctx: &Ctx) -> String {
        let key = Self::fmt_name(gs(rule, "alert_key").unwrap_or(""), ctx);
        let text = Self::fmt_name(gs(rule, "alert_text").unwrap_or(""), ctx);
        self.alert(&key, &text);
        gs(rule, "note").unwrap_or("alerted").to_string()
    }

    fn act_restart(&mut self, rule: &Value, ctx: &Ctx) -> String {
        let (n, st) = (ctx.name.as_str(), ctx.st.as_str());
        let fail_text = Self::fmt_name(
            gs(rule, "fail_alert_text").unwrap_or("herdr-declare supervisor: could not restart {name}. Check herdr."),
            ctx,
        );
        let rm = format!("{}/{n}.restart", self.sup);
        let wait = gi(rule, "cooldown").unwrap_or(0) - (self.now - self.mtime(&rm));
        if wait > 0 {
            return format!("restart skipped, cooldown {wait}s left ({st})");
        }
        if get_truthy(rule, "recheck_output", false) {
            if self.dry {
                return "login prompt, would restart".into();
            }
            if self.restart(n) {
                self.touch(&rm);
                (self.sleep)(gi(rule, "recheck_wait").unwrap_or(20).max(0) as u64);
                let tail = self.tail(n, gi(self.g, "login_tail_lines").unwrap_or(8) as usize);
                if re_search(gs(rule, "output").unwrap_or(""), &tail, true) {
                    let (k, t) = (gs(rule, "alert_key").unwrap_or(""), Self::fmt_name(gs(rule, "alert_text").unwrap_or(""), ctx));
                    self.alert(k, &t);
                    return "restarted but still logged out, texted the owner".into();
                }
                return "login prompt, restarted with current login".into();
            }
            self.alert(&format!("{n}-restart"), &fail_text);
            return "login prompt, restart FAILED".into();
        }
        if self.dry {
            return format!("would restart ({st})");
        }
        if self.restart(n) {
            self.touch(&rm);
            return format!("restarted ({st})");
        }
        self.alert(&format!("{n}-restart"), &fail_text);
        "restart FAILED".into()
    }

    fn act_rearm(&mut self, rule: &Value, ctx: &Ctx) -> String {
        let (n, st) = (ctx.name.as_str(), ctx.st.as_str());
        let rf = format!("{}/{n}.rearm", self.sup);
        let last = self.readf(&rf);
        let due = self.now - last >= gi(rule, "min_gap").unwrap_or(0)
            || (get_truthy(rule, "unless_state_changed", false) && ctx.smt > last);
        if !due {
            return format!("idle, re-arm not due ({st})");
        }
        if self.dry {
            return format!("would re-arm ({st})");
        }
        let text = format!("{} {}", self.loop_prompt, gs(rule, "prompt_suffix").unwrap_or("")).trim_end().to_string();
        if self.prompt(n, &text) {
            self.write(&rf, &self.now.to_string());
            return format!("re-armed ({st})");
        }
        format!("re-arm FAILED ({st})")
    }

    fn act_route_proposal(&mut self, rule: &Value, ctx: &Ctx) -> String {
        let n = ctx.name.as_str();
        let (mut blocked, mut proposed) = (String::new(), String::new());
        let lines = read_text(&ctx.file).map(|t| py_splitlines(&t)).unwrap_or_default();
        for l in &lines {
            if blocked.is_empty() && re_search(r"^blocked on [^:]+:", l, true) {
                blocked = l.clone();
            }
            if proposed.is_empty() && re_search(r"^proposed while blocked:", l, true) {
                proposed = l.clone();
            }
        }
        let h = posix_cksum(format!("{blocked}\n{proposed}").as_bytes()).to_string();
        let pf = format!("{}/{n}.proposal", self.sup); // "<hash> <first-seen epoch> <coceo-notified> <employee-nudged>"
        let (mut ph, mut pt, mut pc, mut pn) = match read_text(&pf).map(|t| t.split_whitespace().map(String::from).collect::<Vec<_>>()) {
            Some(t) if t.len() >= 4 && t[1].parse::<i64>().is_ok() => {
                (t[0].clone(), t[1].parse::<i64>().unwrap_or(0), t[2].clone(), t[3].clone())
            }
            _ => (String::new(), 0, "0".to_string(), "0".to_string()),
        };
        if ph != h {
            (ph, pt, pc, pn) = (h, self.now, "0".into(), "0".into());
        }
        let decided = {
            let p = gs(rule, "decided_regex").unwrap_or("");
            let k = gi(rule, "decided_lines").unwrap_or(40).max(0) as usize;
            lines.iter().take(k).any(|l| re_search(p, l, false))
        };
        let mut act;
        if decided {
            act = "proposing, coordinator decision recorded".to_string();
        } else {
            act = "proposing, waiting on coordinator".to_string();
            if pc != "1" && self.coceo.is_some() {
                let after = |s: &str| trunc(s.split_once(':').map_or(s, |x| x.1));
                let msg = gs(rule, "route_text")
                    .unwrap_or("")
                    .replace("{name}", n)
                    .replace("{blocked}", &after(&blocked))
                    .replace("{proposed}", &after(&proposed));
                let coceo = self.coceo.clone().unwrap_or_default();
                if self.dry {
                    act = "would prompt coordinator with proposal".into();
                } else if self.prompt(&coceo, &msg) {
                    pc = "1".into();
                    act = "proposal sent to coordinator".into();
                } else {
                    act = "proposal prompt to coordinator FAILED".into();
                }
            } else if pc != "1" {
                act = "proposing, no coordinator agent to tell".into();
            }
            let wait = gi(rule, "nudge_after").unwrap_or(1800);
            if pn != "1" && self.now - pt >= wait {
                if self.dry {
                    act += &format!("; would nudge {n} (30 min, no answer)");
                } else if self.prompt(n, gs(rule, "nudge_text").unwrap_or("")) {
                    pn = "1".into();
                    act += &format!("; nudged {n} after 30 min");
                }
            }
        }
        self.write(&pf, &format!("{ph} {pt} {pc} {pn}"));
        act
    }

    // ---- schedules ----
    fn window(&self, s: &'a Value) -> Option<&'a Value> {
        let t = local(self.now);
        use chrono::{Datelike, Timelike};
        let wday = t.weekday().number_from_monday() as i64;
        for w in s["windows"].as_array().into_iter().flatten() {
            if let Some(days) = w.get("days") {
                if !days.as_array().is_some_and(|d| d.iter().any(|x| x.as_i64() == Some(wday))) {
                    continue;
                }
            }
            if let Some(when) = w.get("when") {
                let quiet = in_quiet_hours(self.cfg, t.hour() as i64);
                if (when.as_str() == Some("quiet")) != quiet {
                    continue;
                }
            } else if !in_hours(t.hour() as i64, &w["hours"]) {
                continue;
            }
            return Some(w);
        }
        None
    }

    fn run_schedules(&mut self) {
        use chrono::{Datelike, TimeZone, Timelike};
        let cfg: &'a Value = self.cfg;
        let Some(scheds) = cfg.get("schedule").and_then(Value::as_array).filter(|a| !a.is_empty()) else { return };
        let t = local(self.now);
        let wday = t.weekday().number_from_monday() as i64;
        for s in scheds {
            if !is_enabled(s) {
                continue; // enabled = false: the entry stays in the manifest, nothing fires
            }
            let sid = gs(s, "id").unwrap_or("");
            let rid = format!("schedule.{sid}");
            // `co-ceo` and `lead` mean the coordinator (else the root agent); any other target is an agent name
            let want = gs(s, "target").unwrap_or("co-ceo");
            let alias = want == "co-ceo" || want == "lead";
            let target = if alias {
                self.coceo.clone().or_else(|| {
                    cfg["agent"].as_array().into_iter().flatten().find(|a| gs(a, "role") == Some("lead")).and_then(|a| gs(a, "name")).map(String::from)
                })
            } else {
                Some(want.to_string())
            };
            let Some(coceo) = target else { continue };
            let lname = if alias { "co-ceo".to_string() } else { coceo.clone() };
            if !alias && self.agent(&coceo).is_none() {
                self.log(&lname, &format!("{sid} target {coceo} is not running, skipped"), &rid);
                continue;
            }
            if self.plan_pending(&coceo) {
                self.log(&lname, "skip plan-pending", "plan.pending");
                continue;
            }
            let mut cst = self.status(&coceo);
            if cst == "not running" {
                cst = String::new();
            }
            let mut mf = format!("{}/sched-{sid}", self.sup);
            if sid == "comms" {
                mf = format!("{}/comms-prompted", self.sup); // same marker as supervise.sh
            }
            let skip = match s.get("skip_status") {
                Some(v) => v.as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(cst.as_str()))),
                None => cst == "working",
            };
            let (mut due, mut detail, mut mark): (bool, String, Option<String>) = (false, String::new(), None);
            let msg_notdue;
            if gs(s, "kind") == Some("interval") {
                let w = self.window(s);
                let ck = gs(s, "checkpoint").filter(|c| !c.is_empty()).map(expand_user);
                let age = match &ck {
                    Some(ck) => self.now - self.mtime(ck),
                    None => self.now - self.mtime(&mf),
                };
                let pa = self.now - self.mtime(&mf);
                match w {
                    None => detail = "outside window".into(),
                    Some(w) => {
                        let gap = gi(w, "gap").unwrap_or(0);
                        due = age >= gap && pa >= gap;
                        detail = format!("{age}s since last");
                    }
                }
                msg_notdue = format!("herdr={cst} {sid} age {age}s, not due or busy");
            } else {
                let days: Vec<i64> = match s.get("days") {
                    Some(d) => d.as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default(),
                    None => (1..=7).collect(),
                };
                let hours: Vec<i64> = s["hours"].as_array().map(|a| a.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
                let hour = t.hour() as i64;
                let slot = format!("{}-{:02}", t.format("%Y-%m-%d"), hour);
                if days.contains(&wday) && hours.contains(&hour) {
                    let mut done = read_marker(&mf).as_deref() == Some(slot.as_str());
                    let ck = gs(s, "checkpoint").filter(|c| !c.is_empty()).map(expand_user);
                    let slot_start = chrono::Local
                        .with_ymd_and_hms(t.year(), t.month(), t.day(), t.hour(), 0, 0)
                        .earliest()
                        .map_or(0, |d| d.timestamp());
                    if let Some(ck) = &ck {
                        if self.mtime(ck) >= slot_start {
                            done = true;
                        }
                    }
                    due = !done;
                    mark = Some(slot.clone());
                    detail = format!("slot {slot}");
                }
                msg_notdue = format!("herdr={cst} {sid} slot not due or already fired");
            }
            if !due || skip {
                self.log(&lname, &msg_notdue, &rid);
                continue;
            }
            if self.prompts_sent > 0 {
                self.log(&lname, &format!("{sid} due ({detail}), deferred: one prompt per run"), &rid);
                continue;
            }
            if self.dry {
                self.log(&lname, &format!("{sid} due ({detail}), would prompt"), &rid);
                self.prompts_sent += 1;
            } else if self.prompt_as("schedule", &coceo, gs(s, "prompt").unwrap_or(""), false) {
                match &mark {
                    Some(m) => self.write(&mf, m),
                    None => self.touch(&mf),
                }
                self.prompts_sent += 1;
                self.log(&lname, &format!("{sid} prompted ({detail})"), &rid);
            } else {
                self.log(&lname, &format!("{sid} prompt FAILED"), &rid);
            }
        }
    }

    // ---- session loops ([[loop]]) ----
    fn loop_marker(&self, lid: &str, agent: &str) -> String {
        format!("{}/loop-{lid}@{agent}.json", self.sup)
    }

    /// `{(id, agent): path}` for every loop marker on disk.
    pub fn loop_markers(&self) -> BTreeMap<(String, String), String> {
        let mut found = BTreeMap::new();
        let Ok(rd) = std::fs::read_dir(&self.sup) else { return found };
        let re = regex::Regex::new(r"^loop-([^@]+)@(.+)\.json$").expect("static regex");
        for e in rd.flatten() {
            let f = e.file_name().to_string_lossy().into_owned();
            if let Some(m) = re.captures(&f) {
                found.insert((m[1].to_string(), m[2].to_string()), format!("{}/{f}", self.sup));
            }
        }
        found
    }

    fn read_loop_marker(&self, path: &str) -> LoopMarker {
        let Some(text) = read_marker(path) else { return LoopMarker::Missing };
        let Ok(m) = serde_json::from_str::<Value>(&text) else { return LoopMarker::Unreadable };
        match (m.get("session").and_then(Value::as_str), m.get("ts").and_then(Value::as_i64)) {
            (Some(s), Some(ts)) if m.is_object() => LoopMarker::Ok {
                session: s.to_string(),
                every: m.get("every").cloned().unwrap_or(Value::Null),
                skill: m.get("skill").cloned().unwrap_or(Value::Null),
                ts,
            },
            _ => LoopMarker::Unreadable,
        }
    }

    fn loop_target(&self, name: &str) -> LoopTarget {
        let Some(a) = self.agent(name) else {
            return LoopTarget { st: "not running".into(), sess: String::new(), why: Some("agent not running".into()) };
        };
        let st = gs(&a, "agent_status").filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
        let sess = a.get("agent_session").and_then(|s| s.get("value")).and_then(Value::as_str).unwrap_or("").to_string();
        if !LOOP_IDLE.contains(&st.as_str()) {
            let why = format!("skipped while {st}, retry next run");
            return LoopTarget { st, sess, why: Some(why) };
        }
        if sess.is_empty() {
            return LoopTarget { st, sess: String::new(), why: Some("no session id reported, retry next run".into()) };
        }
        if self.messaged.contains(name) {
            return LoopTarget { st, sess, why: Some("agent already messaged this run, retry next run".into()) };
        }
        if self.plan_pending(name) {
            return LoopTarget { st, sess, why: Some("skipped, plan dialog pending".into()) };
        }
        LoopTarget { st, sess, why: None }
    }

    fn drop_loop_marker(&self, path: &str) {
        if !self.dry {
            let _ = std::fs::remove_file(path);
        }
    }

    /// A marker with no enabled [[loop]] behind it: ask the session that holds the job to delete it.
    fn remove_loop(&mut self, lid: &str, name: &str, path: &str) {
        let rid = format!("loop.{lid}");
        let m = self.read_loop_marker(path);
        let (msess, mts) = match &m {
            LoopMarker::Missing => return,
            LoopMarker::Unreadable => (None, 0),
            LoopMarker::Ok { session, ts, .. } => (Some(session.clone()), *ts),
        };
        if msess.is_some() && self.now - mts > LOOP_JOB_LIFE {
            self.drop_loop_marker(path);
            self.log(name, "loop off, job has expired, marker cleared", &rid);
            return;
        }
        let tg = self.loop_target(name);
        // A different session does not hold the job. Keep the marker: resuming that session restores it.
        if let Some(ms) = &msess {
            if !tg.sess.is_empty() && &tg.sess != ms {
                self.log(name, &format!("herdr={} loop off, not installed in this session, nothing sent", tg.st), &rid);
                return;
            }
        }
        if let Some(why) = &tg.why {
            self.log(name, &format!("herdr={} loop off, removal pending: {why}", tg.st), &rid);
            return;
        }
        if self.dry {
            self.messaged.insert(name.to_string());
            self.log(name, &format!("herdr={} loop off, would send removal", tg.st), &rid);
            return;
        }
        let text = format!(
            "[supervisor] Session loop {lid} is turned off in the herdr-declare manifest. Use CronList and CronDelete \
             to delete every scheduled job whose prompt contains \"[loop-id: {lid}]\". Do not create a new one."
        );
        if !self.prompt_as("supervisor", name, &text, false) {
            self.log(name, &format!("herdr={} loop removal send FAILED, marker kept", tg.st), &rid);
            return;
        }
        self.drop_loop_marker(path);
        self.log(name, &format!("herdr={} loop off, removal sent, marker cleared", tg.st), &rid);
    }

    fn install_loop(&mut self, lp: &Value) {
        let lid = gs(lp, "id").unwrap_or("");
        let name = gs(lp, "agent").unwrap_or("");
        let every = gs(lp, "every").unwrap_or("");
        let skill = gs(lp, "skill").unwrap_or("");
        let rid = format!("loop.{lid}");
        let path = self.loop_marker(lid, name);
        let m = self.read_loop_marker(&path);
        let tg = self.loop_target(name);
        let (st, sess) = (tg.st.clone(), tg.sess.clone());
        // replace: the session may still hold an older job with this id, which must be deleted first.
        let (reason, replace): (&str, bool) = match &m {
            LoopMarker::Missing => ("not installed", false),
            LoopMarker::Unreadable => ("unreadable marker", true),
            LoopMarker::Ok { every: e, skill: s, .. } if (e, s) != (&json!(every), &json!(skill)) => {
                ("every or skill changed", true)
            }
            LoopMarker::Ok { session, .. } if !sess.is_empty() && &sess != session => ("new session", false),
            LoopMarker::Ok { ts, .. } if self.now - ts > LOOP_REINSTALL_AFTER => ("marker older than 25 days", true),
            LoopMarker::Ok { .. } if !sess.is_empty() => {
                self.log(name, &format!("herdr={st} loop installed ({every})"), &rid);
                return;
            }
            LoopMarker::Ok { .. } => ("session unknown", false),
        };
        if let Some(why) = &tg.why {
            self.log(name, &format!("herdr={st} loop install pending ({reason}): {why}"), &rid);
            return;
        }
        if self.dry {
            self.messaged.insert(name.to_string());
            self.log(name, &format!("herdr={st} would install loop ({reason})"), &rid);
            return;
        }
        // Session loops are always session-only: the skill reads local files, so a cloud schedule would fail,
        // and the cloud-or-session question would block an unattended pane.
        let root = gs(self.cfg, "_repo_root").unwrap_or("");
        let skill_path = format!("{root}/.claude/skills/{skill}/SKILL.md");
        let job = format!(
            "{every} Read {skill_path} and follow it. (Schedule this in this session only, with CronCreate. Do not \
             offer or ask about a cloud schedule.) [loop-id: {lid}]"
        );
        // a front agent gets inbox messages, not typed input, and the inbox cannot run a slash command: use the Skill-tool form
        let front = self.intercom.as_ref().is_some_and(|i| i.is_front(name));
        let text = if front && !replace {
            format!("[supervisor] Use the Skill tool to run the loop skill with exactly these arguments: {job}")
        } else if replace {
            // Not a slash command, so the delete can come first; the session then runs /loop itself.
            format!(
                "[supervisor] First use CronList and CronDelete to delete every scheduled job whose prompt contains \
                 \"[loop-id: {lid}]\". Then use the Skill tool to run the loop skill with exactly these arguments: {job}"
            )
        } else {
            format!("/loop {job}")
        };
        if !self.prompt_as("supervisor", name, &text, false) {
            self.log(name, &format!("herdr={st} loop install send FAILED ({reason}), no marker written"), &rid);
            return;
        }
        let marker = format!(
            "{{\"session\": {}, \"every\": {}, \"skill\": {}, \"ts\": {}}}",
            py_json_str(&sess),
            py_json_str(every),
            py_json_str(skill),
            self.now
        );
        self.write(&path, &marker);
        self.log(name, &format!("herdr={st} loop install sent ({reason}, {every})"), &rid);
    }

    /// At most one message per agent per run; removals go first. One log line per loop. `only` limits the work to
    /// one agent (the runner's per-event delivery).
    fn run_loops(&mut self, only: Option<&str>) {
        let cfg: &'a Value = self.cfg;
        let loops: Vec<&Value> = cfg.get("loop").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
        let on: Vec<(&Value, (String, String))> = loops
            .iter()
            .filter(|lp| is_enabled(lp))
            .map(|lp| (*lp, (gs(lp, "id").unwrap_or("").to_string(), gs(lp, "agent").unwrap_or("").to_string())))
            .collect();
        let on_keys: BTreeSet<&(String, String)> = on.iter().map(|(_, k)| k).collect();
        let markers = self.loop_markers();
        let want = |agent: &str| only.is_none_or(|o| o == agent);
        for lp in &loops {
            let key = (gs(lp, "id").unwrap_or("").to_string(), gs(lp, "agent").unwrap_or("").to_string());
            if !is_enabled(lp) && !markers.contains_key(&key) && want(&key.1) {
                self.log(&key.1, "loop disabled, nothing installed", &format!("loop.{}", key.0));
            }
        }
        for (k, path) in markers.iter().filter(|(k, _)| !on_keys.contains(k)) {
            if want(&k.1) {
                self.remove_loop(&k.0, &k.1, path);
            }
        }
        for (lp, k) in &on {
            if want(&k.1) {
                self.install_loop(lp);
            }
        }
    }

    pub fn run_all(&mut self) {
        self.coceo = self.find_coceo();
        if self.coceo.is_none() {
            let names: Vec<&str> = self.g["coceo_names"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            let msg = format!(
                "LOUD: no coordinator agent registered in herdr (looked for {}). Proposals cannot be routed; not starting it.",
                names.join(", ")
            );
            self.log("co-ceo", &msg, "globals.coceo");
        }
        self.run_schedules();
        for emp in self.employees() {
            let n = gs(emp, "name").unwrap_or("").to_string();
            if self.skip.contains(&n) {
                self.log(&n, "rename from the old name pending, not started or restarted this run", "declare.rename");
                continue;
            }
            if let Some(why) = self.rename_blocked(&n) {
                self.log(&n, &format!("rename pending: {why}, not started or restarted this run"), "declare.rename");
                continue;
            }
            self.run_employee(emp);
        }
        self.run_loops(None);
    }

    /// The loops of one agent (the runner calls this when the agent turns idle or done).
    pub fn run_loops_for(&mut self, agent: &str) {
        self.messaged.clear();
        self.run_loops(Some(agent));
    }
}

fn in_quiet_hours(cfg: &Value, h: i64) -> bool {
    let q = &cfg["globals"]["quiet_hours"];
    let start = q.get(0).and_then(Value::as_i64).unwrap_or(0);
    let end = q.get(1).and_then(Value::as_i64).unwrap_or(0);
    if start == end {
        return false;
    }
    if start < end { start <= h && h < end } else { h >= start || h < end }
}

/// `template.format(**kw)` for the `{name}` style fields the manifest allows, with `{{` and `}}` escapes.
fn py_format(t: &str, kw: &[(&str, &str)]) -> String {
    let mut out = String::new();
    let mut it = t.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '{' if it.peek() == Some(&'{') => {
                it.next();
                out.push('{');
            }
            '}' if it.peek() == Some(&'}') => {
                it.next();
                out.push('}');
            }
            '{' => {
                let mut f = String::new();
                for d in it.by_ref() {
                    if d == '}' {
                        break;
                    }
                    f.push(d);
                }
                if let Some((_, v)) = kw.iter().find(|(k, _)| *k == f) {
                    out.push_str(v);
                }
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    const WT: &str = "/wt/emp-product";

    /// Answers git worktree list for the employee and records every command.
    struct FakeRunner(String);
    impl Runner for FakeRunner {
        fn run(&self, argv: &[String], _env: Option<&[(String, String)]>) -> (i32, String) {
            if argv.contains(&"worktree".to_string()) {
                return (0, self.0.clone());
            }
            (1, String::new())
        }
    }

    fn agent(pane: &str, name: Option<&str>, cwd: &str) -> Value {
        let mut a = json!({"agent_status": "idle", "focused": false, "pane_id": pane, "revision": 1, "tab_id": "t1",
            "terminal_id": "x", "workspace_id": "w1", "agent": "codex", "cwd": cwd});
        if let Some(n) = name {
            a["name"] = json!(n);
        }
        a
    }

    /// A herdr socket serving agent.list / agent.get / agent.rename over `agents`; returns the rename calls.
    fn fake_herdr(dir: &Path, agents: Vec<Value>) -> (Client, Arc<Mutex<Vec<(String, String)>>>) {
        let sock = dir.join("herdr.sock");
        let l = UnixListener::bind(&sock).unwrap();
        let agents = Arc::new(Mutex::new(agents));
        let renames = Arc::new(Mutex::new(Vec::new()));
        let (a2, r2) = (agents.clone(), renames.clone());
        std::thread::spawn(move || {
            for conn in l.incoming().flatten() {
                let mut line = String::new();
                if BufReader::new(&conn).read_line(&mut line).is_err() {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap_or_default();
                let p = &req["params"];
                let mut ag = a2.lock().unwrap();
                let res = match req["method"].as_str().unwrap_or("") {
                    "agent.list" => json!({"result": {"agents": *ag}}),
                    "agent.get" => match ag.iter().find(|a| a["name"] == p["target"] || a["pane_id"] == p["target"]) {
                        Some(a) => json!({"result": {"agent": a}}),
                        None => json!({"error": {"code": "agent_not_found", "message": "no such agent"}}),
                    },
                    "agent.rename" => {
                        let (t, n) = (p["target"].as_str().unwrap().to_string(), p["name"].as_str().unwrap().to_string());
                        for a in ag.iter_mut().filter(|a| a["pane_id"] == p["target"]) {
                            a["name"] = json!(n);
                        }
                        r2.lock().unwrap().push((t, n));
                        json!({"result": {}})
                    }
                    _ => json!({"error": {"code": "unknown", "message": "unsupported"}}),
                };
                let _ = (&conn).write_all(format!("{res}\n").as_bytes());
            }
        });
        (Client::with_socket(sock), renames)
    }

    /// Run `product` through two rules: running -> leave, not running -> restart (no script, so it logs and fails).
    fn run_product(tag: &str, agents: Vec<Value>, dry: bool) -> (String, Vec<(String, String)>) {
        let dir = std::env::temp_dir().join(format!("hd-adopt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (client, renames) = fake_herdr(&dir, agents);
        let cfg = json!({
            "_repo_root": "/repo",
            "globals": {"supervise_log": dir.join("logs/supervise.log").to_string_lossy()},
            "relay": {"employees_dir": dir.join("emp").to_string_lossy()},
            "supervisor": {},
            "rule": [
                {"id": "alive", "herdr": ["running"], "action": "leave"},
                {"id": "not-running", "herdr": ["not running"], "action": "restart"},
            ],
        });
        let porcelain = format!("worktree /repo\nHEAD aaa\nbranch refs/heads/main\n\nworktree {WT}\nHEAD bbb\nbranch refs/heads/emp/product\n");
        let mut sup = Supervisor::new(&cfg, client, dry);
        sup.run = Box::new(FakeRunner(porcelain));
        sup.out_mode = OutMode::Collect;
        let rid = sup.run_employee(&json!({"name": "product", "role": "employee"}));
        let out = (rid, sup.lines.join("\n"));
        let r = renames.lock().unwrap().clone();
        let _ = std::fs::remove_dir_all(&dir);
        (format!("{} || {}", out.0, out.1), r)
    }

    #[test]
    fn unnamed_agent_in_worktree_is_renamed_not_restarted() {
        let (out, ren) = run_product("one", vec![agent("p1", None, WT), agent("p2", Some("ops"), "/wt/emp-ops")], false);
        assert_eq!(ren, vec![("p1".to_string(), "product".to_string())]);
        assert!(out.starts_with("alive ||"), "{out}");
        assert!(out.contains("adopted unnamed agent in p1 (renamed), not restarted"), "{out}");
    }

    #[test]
    fn foreground_cwd_and_empty_name_also_match() {
        let mut a = agent("p1", Some(""), "/elsewhere");
        a["foreground_cwd"] = json!(format!("{WT}/"));
        let (_, ren) = run_product("fg", vec![a], false);
        assert_eq!(ren.len(), 1);
    }

    #[test]
    fn no_match_falls_through_to_restart_rule() {
        let (out, ren) = run_product("none", vec![agent("p1", None, "/wt/emp-other"), agent("p2", Some("ops"), WT)], false);
        assert!(ren.is_empty());
        assert!(out.starts_with("not-running ||"), "{out}");
    }

    #[test]
    fn two_matches_do_not_rename() {
        let (out, ren) = run_product("two", vec![agent("p1", None, WT), agent("p2", None, WT)], false);
        assert!(ren.is_empty());
        assert!(out.starts_with("not-running ||"), "{out}");
        assert!(out.contains("2 unnamed agents"), "{out}");
    }

    #[test]
    fn dry_mode_does_not_rename() {
        let (out, ren) = run_product("dry", vec![agent("p1", None, WT)], true);
        assert!(ren.is_empty());
        assert!(out.contains("would adopt unnamed agent in p1"), "{out}");
    }

    fn budget_rule_hits(file: Option<&Path>, name: &str) -> bool {
        let g = match file {
            Some(f) => json!({"budget_state_file": f.to_string_lossy()}),
            None => json!({}),
        };
        let cfg = json!({"_repo_root": "/repo", "globals": g, "supervisor": {}, "rule": []});
        let sup = Supervisor::new(&cfg, Client::with_socket(PathBuf::from("/nonexistent.sock")), true);
        let mut ctx = Ctx {
            name: name.into(),
            st: "idle".into(),
            line: String::new(),
            file: String::new(),
            smt: 0,
            short: name.into(),
            tail: None,
        };
        sup.match_rule(&json!({"budget_tier": ["paused"], "action": "leave"}), &mut ctx)
    }

    fn budget_file(tag: &str, body: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("hd-budget-{tag}-{}.json", std::process::id()));
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn budget_tier_matches_listed_tier() {
        let f = budget_file("hit", r#"{"alpha": {"tier": "paused", "x": 1}, "_mode": "ok"}"#);
        assert!(budget_rule_hits(Some(&f), "alpha"));
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn budget_tier_other_tier_does_not_match() {
        let f = budget_file("other", r#"{"alpha": {"tier": "ok"}}"#);
        assert!(!budget_rule_hits(Some(&f), "alpha"));
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn budget_tier_missing_file_or_invalid_json_does_not_match() {
        let missing = std::env::temp_dir().join(format!("hd-budget-missing-{}.json", std::process::id()));
        assert!(!budget_rule_hits(Some(&missing), "alpha"));
        let f = budget_file("bad", "{not json");
        assert!(!budget_rule_hits(Some(&f), "alpha"));
        let _ = std::fs::remove_file(f);
    }

    #[test]
    fn budget_tier_absent_name_or_non_object_entry_does_not_match() {
        let f = budget_file("absent", r#"{"beta": {"tier": "paused"}, "alpha": "paused", "gamma": {"tier": 3}, "_mode": {"tier": "paused"}}"#);
        assert!(!budget_rule_hits(Some(&f), "alpha"));
        assert!(!budget_rule_hits(Some(&f), "gamma"));
        assert!(!budget_rule_hits(Some(&f), "delta"));
        assert!(!budget_rule_hits(Some(&f), "_mode"));
        let _ = std::fs::remove_file(f);
    }
}
