//! `plan` and `apply`: port of the original declare script. Every line text is the f-string of the Python.
use crate::state::{load_state, new_state, save_state, State, StateError};
use crate::supervisor::{OutMode, Supervisor};
use crate::util::*;
use hd_herdr::Client;
use hd_manifest::Manifest;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

mod queue_start;
mod steps;

/// More agent removals than this need --yes.
pub const GATE: usize = 3;
const PAUSE_RULE: &str = "declare.delete";
/// A branch with nothing outside base + these has no unmerged work. `runtime.globals.merged_into` adds more.
const MERGED_INTO: [&str; 1] = ["main"];
/// Base branch of an agent worktree when the manifest names none (`defaults.agent.base`).
const DEFAULT_BASE: &str = "main";

struct Before {
    agents: BTreeSet<String>,
    ws: BTreeSet<String>,
}

/// dirty / unmerged counts (None = could not read), plus the Rust-only extras (deliberate divergence from
/// declare.py, see CONTRACT.md 4): ignored files outside build dirs, commits no branch or remote holds, and commits
/// past the base that no remote holds.
#[derive(Clone, Copy)]
struct WtStatus {
    dirty: Option<i64>,
    unmerged: Option<i64>,
    ignored: Option<i64>,
    stray: Option<i64>,
    unpushed: Option<i64>,
}

/// Ignored directories that are safe to lose with a worktree.
const BUILD_DIRS: [&str; 4] = ["target", "node_modules", ".next", "dist"];

impl WtStatus {
    fn zero() -> Self {
        WtStatus { dirty: Some(0), unmerged: Some(0), ignored: Some(0), stray: Some(0), unpushed: Some(0) }
    }

    fn is_clean(&self) -> bool {
        self.dirty == Some(0)
            && self.unmerged == Some(0)
            && self.ignored == Some(0)
            && self.stray == Some(0)
            && self.unpushed == Some(0)
    }

    fn describe(&self) -> String {
        let d = match self.dirty {
            None => "uncommitted state unreadable".to_string(),
            Some(n) => format!("{n} uncommitted files"),
        };
        let u = match self.unmerged {
            None => "unmerged state unreadable".to_string(),
            Some(n) => format!("{n} unmerged commits"),
        };
        let mut out = format!("{d} and {u}");
        for (v, what) in [(self.ignored, "ignored files"), (self.stray, "commits on no branch"), (self.unpushed, "unpushed commits")] {
            match v {
                None => out += &format!(" and {what} unreadable"),
                Some(0) => {}
                Some(n) => out += &format!(" and {n} {what}"),
            }
        }
        out
    }
}

struct Rename {
    old: String,
    new: String,
}

pub struct Declare<'a> {
    cfg: &'a Value,
    manifest: &'a Manifest,
    pub sup: Supervisor<'a>,
    client: Client,
    state_path: PathBuf,
    apply: bool,
    yes: bool,
    root: String,
    git_root: String,
    agents: IndexMap<String, &'a Value>,
    builtin: IndexMap<String, &'a Value>,
    hier: IndexMap<String, Option<String>>,
    needs: Vec<String>,
    fresh: BTreeSet<String>,
    counts: [i64; 3],
    cache: HashMap<String, Option<Vec<Value>>>,
    python: String,
}

fn obj(v: &mut Value) -> &mut Map<String, Value> {
    if !v.is_object() {
        *v = json!({});
    }
    v.as_object_mut().expect("object")
}

fn remove_first(list: &mut Vec<Value>, e: &Value) {
    if let Some(i) = list.iter().position(|x| x == e) {
        list.remove(i);
    }
}

impl<'a> Declare<'a> {
    pub fn new(
        cfg: &'a Value,
        manifest: &'a Manifest,
        state_path: PathBuf,
        apply: bool,
        yes: bool,
        git_repo: Option<String>,
        client: Client,
    ) -> Self {
        let root = gs(cfg, "_repo_root").unwrap_or("").to_string();
        let mut sup = Supervisor::new(cfg, client.clone(), !apply);
        sup.out_mode = if apply { OutMode::Print } else { OutMode::Collect };
        for a in manifest.agents() {
            if !a.renamed_from.is_empty() {
                sup.renamed_from.insert(a.name.clone(), a.renamed_from.clone());
            }
        }
        // Built-in agents (role "builtin": the supervisor) are run by herdr-declare itself: never a session, tab,
        // worktree or state record, so they stay out of `agents`. Tree only.
        let mut agents = IndexMap::new();
        let mut builtin = IndexMap::new();
        for a in cfg["agent"].as_array().into_iter().flatten() {
            let name = gs(a, "name").unwrap_or("").to_string();
            if gs(a, "role") == Some("builtin") {
                builtin.insert(name, a);
            } else {
                agents.insert(name, a);
            }
        }
        Declare {
            cfg,
            manifest,
            sup,
            client,
            state_path,
            apply,
            yes,
            git_root: git_repo.unwrap_or_else(|| root.clone()),
            root,
            agents,
            builtin,
            hier: manifest.hierarchy(),
            needs: Vec::new(),
            fresh: BTreeSet::new(),
            counts: [0; 3],
            cache: HashMap::new(),
            python: gs(&cfg["_machine"], "python").unwrap_or("python3").to_string(),
        }
    }

    // ---------- output ----------
    fn say(&mut self, mark: &str, text: &str) {
        match mark {
            "+" => self.counts[0] += 1,
            "~" => self.counts[1] += 1,
            "-" => self.counts[2] += 1,
            _ => {}
        }
        outln(&format!("{mark} {text}"));
    }

    fn out(&self, s: &str) {
        outln(s);
    }

    /// One supervise.log line per delete action (apply only). say() already printed the diff line.
    fn dlog(&mut self, name: &str, msg: &str, rule: &str) {
        if !self.apply {
            return;
        }
        let keep = self.sup.out_mode;
        self.sup.out_mode = OutMode::Silent;
        self.sup.log(name, msg, rule);
        self.sup.out_mode = keep;
    }

    // ---------- herdr (read-only calls, plus tab/workspace close in apply) ----------
    fn hj(&self, method: &str, params: Value) -> Option<Value> {
        self.client.call(method, params).ok()
    }

    fn workspaces(&mut self) -> Option<Vec<Value>> {
        if !self.cache.contains_key("ws") {
            let r = self.hj("workspace.list", json!({})).map(|r| list_of(&r, "workspaces"));
            self.cache.insert("ws".into(), r);
        }
        self.cache["ws"].clone()
    }

    fn tabs(&mut self, ws: &str) -> Option<Vec<Value>> {
        let key = format!("tabs:{ws}");
        if !self.cache.contains_key(&key) {
            let r = self.hj("tab.list", json!({"workspace_id": ws})).map(|r| list_of(&r, "tabs"));
            self.cache.insert(key.clone(), r);
        }
        self.cache[&key].clone()
    }

    fn panes(&mut self, ws: &str) -> Option<Vec<Value>> {
        let key = format!("panes:{ws}");
        if !self.cache.contains_key(&key) {
            let r = self.hj("pane.list", json!({"workspace_id": ws})).map(|r| list_of(&r, "panes"));
            self.cache.insert(key.clone(), r);
        }
        self.cache[&key].clone()
    }

    fn forget(&mut self) {
        self.cache.clear();
    }

    fn ws_id(&mut self, label: &str) -> Option<String> {
        self.workspaces()
            .unwrap_or_default()
            .iter()
            .find(|w| gs(w, "label") == Some(label))
            .and_then(|w| gs(w, "workspace_id").map(String::from))
    }

    // ---------- git ----------
    fn git(&self, args: &[&str], cwd: Option<&str>) -> (i32, String) {
        let mut argv: Vec<String> = vec!["git".into(), "-C".into(), cwd.unwrap_or(&self.git_root).into()];
        argv.extend(args.iter().map(|s| s.to_string()));
        self.sup.run.run(&argv, None)
    }

    /// `{branch: path}` from git worktree list --porcelain.
    fn worktrees(&self) -> BTreeMap<String, String> {
        let (rc, out) = self.git(&["worktree", "list", "--porcelain"], None);
        let mut found = BTreeMap::new();
        let mut path: Option<String> = None;
        if rc == 0 {
            for line in py_splitlines(&out) {
                if let Some(p) = line.strip_prefix("worktree ") {
                    path = Some(p.to_string());
                } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
                    if let Some(p) = &path {
                        found.insert(b.to_string(), p.clone());
                    }
                }
            }
        }
        found
    }

    /// None when the worktree is gone, else {dirty, unmerged}. Clean = no uncommitted or untracked files AND no
    /// commits outside base, main and `globals.merged_into`.
    fn wt_status(&self, wt: &Value) -> Option<WtStatus> {
        let path = gs(wt, "path").unwrap_or("");
        if !Path::new(path).is_dir() {
            return None;
        }
        let (rc, out) = self.git(&["status", "--porcelain"], Some(path));
        let dirty = if rc == 0 { Some(py_splitlines(&out).len() as i64) } else { None };
        let base = gs(wt, "base").filter(|b| !b.is_empty()).unwrap_or(DEFAULT_BASE);
        let extra: Vec<&str> = self.cfg["globals"]["merged_into"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let refs: Vec<&str> = std::iter::once(base)
            .chain(MERGED_INTO)
            .chain(extra)
            .filter(|r| self.git(&["rev-parse", "--verify", "-q", r], None).0 == 0)
            .collect();
        let branch = gs(wt, "branch").unwrap_or("");
        let mut unmerged = None;
        if !refs.is_empty() && self.git(&["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")], None).0 == 0 {
            let mut args = vec!["rev-list", "--count", branch, "--not"];
            args.extend(refs.iter());
            unmerged = self.count(&args, None);
        } else if !refs.is_empty() {
            unmerged = Some(0); // no such branch: nothing on it to lose (detached work is counted in `stray`)
        }
        // ignored files outside the known build dirs are lost with the worktree (declare.py misses them)
        // (file by file: `status --ignored` folds a wholly ignored directory into one line)
        let (rc, out) = self.git(&["ls-files", "-z", "--others", "--ignored", "--exclude-standard"], Some(path));
        let ignored = (rc == 0).then(|| {
            out.split('\0')
                .filter(|p| !p.is_empty())
                .filter(|p| !p.split('/').any(|c| BUILD_DIRS.contains(&c)))
                .count() as i64
        });
        // commits reachable from the worktree's HEAD that no branch or remote ref holds (detached or mid-rebase work)
        let stray = self.count(&["rev-list", "--count", "HEAD", "--not", "--branches", "--remotes"], Some(path));
        // commits on the branch past its base that no remote holds (only judged when the repo has a remote)
        let has_remote = {
            let (rc, out) = self.git(&["for-each-ref", "--count=1", "refs/remotes"], None);
            rc == 0 && !out.trim().is_empty()
        };
        let branch_exists = self.git(&["rev-parse", "--verify", "-q", &format!("refs/heads/{branch}")], None).0 == 0;
        let unpushed = if !has_remote || !branch_exists {
            Some(0)
        } else if self.git(&["rev-parse", "--verify", "-q", base], None).0 == 0 {
            self.count(&["rev-list", "--count", branch, "--not", "--remotes", base], None)
        } else {
            self.count(&["rev-list", "--count", branch, "--not", "--remotes"], None)
        };
        Some(WtStatus { dirty, unmerged, ignored, stray, unpushed })
    }

    /// `git rev-list --count ...` (main checkout unless `cwd`), None when unreadable.
    fn count(&self, args: &[&str], cwd: Option<&str>) -> Option<i64> {
        let (rc, out) = self.git(args, cwd);
        let t = out.trim();
        if rc == 0 && !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()) { t.parse().ok() } else { None }
    }

    /// git worktree remove (no --force), then branch -d (no -D). True when the worktree is gone.
    fn remove_worktree(&mut self, wt: &Value, who: &str) -> bool {
        let path = gs(wt, "path").unwrap_or("").to_string();
        let branch = gs(wt, "branch").unwrap_or("").to_string();
        if self.git(&["worktree", "remove", &path], None).0 != 0 {
            self.say("!", &format!("worktree {}: git worktree remove refused, left in place", basename(&path)));
            self.dlog(who, &format!("worktree {path} remove refused, kept"), "declare.worktree");
            return false;
        }
        let rc = self.git(&["branch", "-d", &branch], None).0;
        let msg = if rc == 0 {
            "removed with its branch".to_string()
        } else {
            format!("removed, branch {branch} kept (git branch -d refused)")
        };
        self.dlog(who, &format!("worktree {path} {msg}"), "declare.worktree");
        true
    }

    // ---------- refresh: record what exists (adopt) and keep last-seen ids current ----------
    /// Record declared agents, bucket workspaces, skill links, schedule and loop markers into st. `before` = what was
    /// running before the supervisor ran: what the supervisor starts afterwards is origin created, the rest adopted.
    fn refresh(&mut self, st: &mut State, adopt: bool, before: &Before) {
        let wts = self.worktrees();
        let agents: Vec<(String, &'a Value)> = self.agents.iter().map(|(k, v)| (k.clone(), *v)).collect();
        for (name, a) in &agents {
            let new = st.agent(name).is_none();
            if new && self.sup.skip.contains(name) {
                continue; // rename pending or failed: the old record stays the only one
            }
            let info = self.sup.agent(name);
            if new {
                let origin = if adopt || before.agents.contains(name) { "adopted" } else { "created" };
                st.section_mut("agents").insert(name.clone(), json!({"origin": origin, "inherited": [], "deleting": null}));
            }
            let hier = self.hier.get(name).cloned().flatten();
            {
                let rec = obj(st.agent_mut(name).expect("record"));
                rec.insert("deleting".into(), Value::Null);
                rec.insert("bucket".into(), a.get("bucket").cloned().unwrap_or(Value::Null));
                rec.insert("reports_to".into(), hier.map_or(Value::Null, Value::String));
                rec.insert("role".into(), a.get("role").cloned().unwrap_or(Value::Null));
                rec.insert("supervised".into(), Value::Bool(a.get("supervised") != Some(&Value::Bool(false))));
            }
            let mut where_ = String::new();
            let bucket = gs(a, "bucket").filter(|b| !b.is_empty()).map(String::from);
            if let Some(info) = &info {
                let rec = obj(st.agent_mut(name).expect("record"));
                rec.insert("workspace_id".into(), info.get("workspace_id").cloned().unwrap_or(Value::Null));
                rec.insert("tab_id".into(), info.get("tab_id").cloned().unwrap_or(Value::Null));
                rec.insert("pane_id".into(), info.get("pane_id").cloned().unwrap_or(Value::Null));
                rec.insert(
                    "session".into(),
                    info.get("agent_session").and_then(|s| s.get("value")).cloned().unwrap_or(Value::Null),
                );
                where_ = format!("running, tab {}", pystr(&rec["tab_id"]));
            } else if let Some(ws) = bucket.as_ref().and_then(|b| self.ws_id(b)) {
                let tabs = self.tabs(&ws).unwrap_or_default();
                let tab = tabs.iter().find(|t| gs(t, "label") == Some(name.as_str()));
                let tpanes: Vec<Value> = self
                    .panes(&ws)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|p| tab.is_some_and(|t| p.get("tab_id") == t.get("tab_id")))
                    .collect();
                // a tab whose pane runs an agent we do not know by name (the live ops session) is not ours
                if let Some(tab) = tab {
                    let rec = obj(st.agent_mut(name).expect("record"));
                    if rec.get("tab_id") != tab.get("tab_id") && !tpanes.iter().any(|p| p.get("agent").is_some_and(truthy)) {
                        let pane = tpanes.first().cloned().unwrap_or_else(|| json!({}));
                        rec.insert("workspace_id".into(), Value::String(ws.clone()));
                        rec.insert("tab_id".into(), tab.get("tab_id").cloned().unwrap_or(Value::Null));
                        rec.insert("pane_id".into(), pane.get("pane_id").cloned().unwrap_or(Value::Null));
                        where_ = format!("not running, tab {}", pystr(&tab["tab_id"]));
                    }
                }
            }
            let branch = format!("emp/{name}");
            {
                let rec = obj(st.agent_mut(name).expect("record"));
                if let Some(path) = wts.get(&branch) {
                    let base = gs(a, "base").filter(|b| !b.is_empty()).unwrap_or(DEFAULT_BASE);
                    rec.insert("worktree".into(), json!({"path": path, "branch": branch, "base": base}));
                    where_ += &format!("{}worktree {}", if where_.is_empty() { "" } else { ", " }, basename(path));
                } else if !rec.contains_key("worktree") {
                    rec.insert("worktree".into(), Value::Null);
                }
            }
            if new && (adopt || before.agents.contains(name)) {
                let w = if where_.is_empty() { "nothing running yet" } else { &where_ };
                self.say("=", &format!("adopt agent {name} ({w})"));
            }
        }
        // bucket workspaces
        let labels: BTreeSet<String> =
            self.agents.values().filter_map(|a| gs(a, "bucket").filter(|b| !b.is_empty()).map(String::from)).collect();
        for label in labels {
            let wid = self.ws_id(&label);
            let have = st.section("workspaces").contains_key(&label);
            match wid {
                Some(wid) if !have => {
                    let origin = if adopt || before.ws.contains(&label) { "adopted" } else { "created" };
                    st.section_mut("workspaces").insert(label.clone(), json!({"id": wid, "origin": origin}));
                    if origin == "adopted" {
                        self.say("=", &format!("adopt workspace {label} ({wid})"));
                    }
                }
                Some(wid) => {
                    obj(st.section_mut("workspaces").get_mut(&label).expect("ws")).insert("id".into(), Value::String(wid));
                }
                None => {}
            }
        }
        // schedules: a record per declared schedule that has fired (marker on disk)
        let cfg: &'a Value = self.cfg;
        for sc in cfg["schedule"].as_array().into_iter().flatten() {
            let sid = gs(sc, "id").unwrap_or("");
            let m = self.sched_marker(sid);
            if Path::new(&m).exists() && !st.section("schedules").contains_key(sid) {
                st.section_mut("schedules").insert(sid.to_string(), json!({"marker": m}));
                if adopt {
                    self.say("=", &format!("adopt schedule {sid} (marker {})", basename(&m)));
                }
            }
        }
        // loops: enabled declared loops that have a marker
        let markers = self.sup.loop_markers();
        let on: BTreeSet<(String, String)> = cfg["loop"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|lp| get_truthy(lp, "enabled", true))
            .map(|lp| (gs(lp, "id").unwrap_or("").to_string(), gs(lp, "agent").unwrap_or("").to_string()))
            .collect();
        for (key, path) in &markers {
            let k = format!("{}@{}", key.0, key.1);
            if on.contains(key) && !st.section("loops").contains_key(&k) {
                st.section_mut("loops").insert(k.clone(), json!({"marker": path}));
                if adopt {
                    self.say("=", &format!("adopt loop {k}"));
                }
            }
        }
        let gone: Vec<String> = st
            .section("loops")
            .iter()
            .filter(|(_, v)| !Path::new(gs(v, "marker").unwrap_or("")).exists())
            .map(|(k, _)| k.clone())
            .collect();
        for k in gone {
            st.section_mut("loops").shift_remove(&k);
        }
    }

    fn sched_marker(&self, sid: &str) -> String {
        format!("{}/{}", self.sup.sup, if sid == "comms" { "comms-prompted".to_string() } else { format!("sched-{sid}") })
    }

    // ---------- agent deletion ----------
    /// Nearest declared ancestor of a removed agent (walks through other removed agents), else None.
    fn lead_of(&self, name: &str, reports: &IndexMap<String, Option<String>>) -> Option<String> {
        let mut seen = BTreeSet::new();
        let mut p = reports.get(name).cloned().flatten();
        while let Some(cur) = p {
            if !seen.insert(cur.clone()) {
                return None;
            }
            if self.agents.contains_key(&cur) {
                return Some(cur);
            }
            p = reports.get(&cur).cloned().flatten();
        }
        None
    }

    fn stop_phase(&self, name: &str, status: &str) -> String {
        let grace = gi(self.sup.g(), "disabled_stop_grace_min").unwrap_or(15) * 60;
        let t0 = self.sup.readf(&format!("{}/{name}.disabled-pause", self.sup.sup));
        if t0 == 0 {
            return format!("send pause, stop after {} min grace if idle, then close tab", grace / 60);
        }
        let left = grace - (self.sup.now - t0);
        if left > 0 {
            return format!("pause sent, {left}s grace left before stop");
        }
        if status != "idle" && status != "done" {
            return format!("grace over, waiting while {status}");
        }
        "stop session, then close tab".into()
    }

    fn delete_agents(&mut self, st: &mut State, removed: &[String], reports: &IndexMap<String, Option<String>>) {
        for n in removed {
            if let Err(ex) = self.delete_agent(st, n, reports) {
                self.say("!", &format!("agent {n}: delete error {ex}"));
                self.dlog(n, &format!("delete error {ex}"), "declare.error");
            }
        }
    }

    fn delete_agent(&mut self, st: &mut State, n: &str, reports: &IndexMap<String, Option<String>>) -> Result<(), String> {
        let rec = st.agent(n).cloned().ok_or_else(|| format!("no record for {n}"))?;
        let coceo_names = self.sup.g()["coceo_names"].as_array().is_some_and(|a| a.iter().any(|x| x.as_str() == Some(n)));
        let hand = rec.get("supervised") == Some(&Value::Bool(false))
            || matches!(gs(&rec, "role"), Some("lead" | "coordinator"))
            || coceo_names
            || self.sup.coceo.as_deref() == Some(n);
        let wt = rec.get("worktree").filter(|w| truthy(w)).cloned();
        if hand {
            self.say("-", &format!("agent {n} (hand-driven, left running)"));
            if let Some(wt) = &wt {
                self.out(&format!("  worktree {} left in place", basename(gs(wt, "path").unwrap_or(""))));
            }
            self.dlog(n, "removed from manifest, hand-driven, left running", "declare.delete");
            self.drop_record(st, n, reports);
            return Ok(());
        }
        let probe = match self.client.agent_get(n) {
            Ok(a) => a.map(|_| self.sup.agent(n).unwrap_or_else(|| json!({}))),
            Err(e) => {
                // a herdr stall is not "not running": never remove a worktree under a session that may be alive
                self.say("!", &format!("agent {n}: herdr did not answer ({e}), delete retried next run"));
                return Ok(());
            }
        };
        if let Some(info) = probe {
            if self.sup.messaged.contains(n) {
                self.say("-", &format!("agent {n} (stop waits, messaged this run)"));
                return Ok(());
            }
            let status = gs(&info, "agent_status").filter(|s| !s.is_empty()).unwrap_or("unknown").to_string();
            let phase = self.stop_phase(n, &status);
            self.say("-", &format!("agent {n} ({phase})"));
            if !self.apply {
                return Ok(());
            }
            {
                let now = self.sup.now;
                let r = obj(st.agent_mut(n).expect("record"));
                let cur = r.get("deleting").filter(|d| truthy(d)).cloned();
                r.insert("deleting".into(), cur.unwrap_or_else(|| json!({"since": iso(now), "phase": "stopping"})));
            }
            self.sup.run_disabled(n, "employee", false, &status, PAUSE_RULE, Some("stop"));
            if self.sup.agent(n).is_some() {
                return Ok(()); // retried next tick
            }
            self.forget(); // the pane list from before the stop still shows the agent
        } else {
            self.say("-", &format!("agent {n} (session not running)"));
        }
        if self.close_tab(n, &rec) && self.retire_worktree(st, n, reports) {
            self.drop_record(st, n, reports);
            self.dlog(n, "removed from manifest, deleted", "declare.delete");
        } else if self.apply {
            let now = self.sup.now;
            if let Some(r) = st.agent_mut(n) {
                let since = r.get("deleting").and_then(|d| d.get("since")).cloned().unwrap_or_else(|| Value::String(iso(now)));
                obj(r).insert("deleting".into(), json!({"since": since, "phase": "worktree"}));
            }
        }
        Ok(())
    }

    /// Forget an agent. Worktrees it held for others move up to its own lead (or to the owner).
    fn drop_record(&mut self, st: &mut State, n: &str, reports: &IndexMap<String, Option<String>>) {
        let lead = self.lead_of(n, reports);
        let inherited: Vec<Value> =
            st.agent(n).and_then(|r| r.get("inherited")).and_then(Value::as_array).cloned().unwrap_or_default();
        for e in inherited {
            match lead.as_deref().filter(|l| st.agent(l).is_some()) {
                Some(l) => {
                    let mut entry = e.clone();
                    obj(&mut entry).insert("relayed".into(), Value::Bool(false));
                    let rec = obj(st.agent_mut(l).expect("lead"));
                    let list = rec.entry("inherited").or_insert_with(|| json!([]));
                    if let Some(a) = list.as_array_mut() {
                        a.push(entry);
                    }
                }
                None => {
                    let mut o = Map::new();
                    for k in ["path", "branch", "base", "from", "since"] {
                        o.insert(k.into(), e.get(k).cloned().unwrap_or(Value::Null));
                    }
                    st.orphans_mut().push(Value::Object(o));
                }
            }
        }
        if self.apply {
            self.sup.clear_disabled_markers(n);
        }
        st.section_mut("agents").shift_remove(n);
    }

    /// True when nothing is left to do for the tab. Closes the recorded tab only when it still exists, is labelled with
    /// the agent name and holds exactly the recorded pane (or one pane when none recorded).
    fn close_tab(&mut self, n: &str, rec: &Value) -> bool {
        let tid = gs(rec, "tab_id").filter(|t| !t.is_empty()).map(String::from);
        let ws = gs(rec, "workspace_id").filter(|t| !t.is_empty()).map(String::from);
        let (Some(tid), Some(ws)) = (tid, ws) else { return true };
        let Some(tabs) = self.tabs(&ws) else {
            self.say("!", &format!("tab {tid} ({n}) left: herdr tab list failed"));
            return false;
        };
        let Some(tab) = tabs.iter().find(|t| gs(t, "tab_id") == Some(tid.as_str())) else { return true };
        let panes: Vec<Value> =
            self.panes(&ws).unwrap_or_default().into_iter().filter(|p| gs(p, "tab_id") == Some(tid.as_str())).collect();
        let want = gs(rec, "pane_id").filter(|p| !p.is_empty());
        if panes.iter().any(|p| p.get("agent").is_some_and(truthy)) {
            self.say("!", &format!("tab {tid} ({n}) left: a pane still runs an agent, delete retried next run"));
            return false;
        }
        if gs(tab, "label") != Some(n)
            || panes.len() != 1
            || want.is_some_and(|w| gs(&panes[0], "pane_id") != Some(w))
            || panes.iter().any(|p| p.get("agent").is_some_and(truthy))
        {
            self.say("!", &format!("tab {tid} ({n}) left: has other panes, still runs an agent, or was renamed"));
            return true; // not ours to close; do not hold the rest of the delete
        }
        self.say("-", &format!("tab {tid} ({n})"));
        if self.apply {
            if self.client.tab_close(&tid).is_err() {
                self.say("!", &format!("tab {tid} ({n}): close failed"));
                return false;
            }
            self.forget();
            self.dlog(n, &format!("tab {tid} closed"), "declare.tab");
        }
        true
    }

    /// Clean: delete with its branch. Dirty: inherit up the hierarchy with one relay, or needs the owner. True when the
    /// agent's record may be dropped.
    fn retire_worktree(&mut self, st: &mut State, n: &str, reports: &IndexMap<String, Option<String>>) -> bool {
        let Some(wt) = st.agent(n).and_then(|r| r.get("worktree")).filter(|w| truthy(w)).cloned() else { return true };
        self.drop_agent_links(st, n);
        let name = basename(gs(&wt, "path").unwrap_or(""));
        let Some(s) = self.wt_status(&wt) else { return true };
        if s.is_clean() {
            self.say("-", &format!("worktree {name} (clean)"));
            return if self.apply { self.remove_worktree(&wt, n) } else { true };
        }
        let entry = json!({"path": wt["path"], "branch": wt["branch"], "base": wt.get("base").cloned().unwrap_or(Value::Null),
            "from": n, "since": iso(self.sup.now)});
        let path = gs(&wt, "path").unwrap_or("").to_string();
        match self.lead_of(n, reports).filter(|l| st.agent(l).is_some()) {
            Some(lead) => {
                self.say("~", &format!("worktree {name} -> inherited by {lead} ({})", s.describe()));
                let mut e = entry;
                obj(&mut e).insert("relayed".into(), Value::Bool(false));
                let rec = obj(st.agent_mut(&lead).expect("lead"));
                if let Some(a) = rec.entry("inherited").or_insert_with(|| json!([])).as_array_mut() {
                    a.push(e);
                }
                // now the lead's; a crash before the record is dropped must not inherit twice
                obj(st.agent_mut(n).expect("record")).insert("worktree".into(), Value::Null);
                self.fresh.insert(path);
                self.relay_pending(st);
            }
            None => {
                st.orphans_mut().push(entry);
                obj(st.agent_mut(n).expect("record")).insert("worktree".into(), Value::Null);
                self.fresh.insert(path.clone());
                self.dlog(n, &format!("worktree {path} has work and no lead, needs the owner"), "declare.orphan");
                if self.apply {
                    self.sup.alert(
                        &format!("declare-orphan-{n}"),
                        &format!(
                            "[herdr-declare] {n} was removed with unmerged work in {path} and no lead to inherit it. Needs you."
                        ),
                    );
                }
            }
        }
        true
    }

    // ---------- inherited / orphan worktrees ----------
    /// One relay per inherited entry, ever: relayed flips to true only after the ledger script accepted it.
    fn relay_pending(&mut self, st: &mut State) {
        if !self.apply {
            return;
        }
        for lead in st.agent_names() {
            let count = st.agent(&lead).and_then(|r| r.get("inherited")).and_then(Value::as_array).map_or(0, Vec::len);
            for i in 0..count {
                let Some(e) = st.agent(&lead).and_then(|r| r["inherited"].get(i)).cloned() else { continue };
                if e.get("relayed").is_some_and(truthy) {
                    continue;
                }
                let s = self.wt_status(&e).unwrap_or(WtStatus::zero());
                let text = format!(
                    "[herdr-declare] {} was removed; its worktree {} (branch {}) has {}. Merge or drop it; herdr-declare deletes it once clean.",
                    pystr(&e["from"]),
                    pystr(&e["path"]),
                    pystr(&e["branch"]),
                    s.describe()
                );
                let Some(ledger) = gs(&self.cfg["globals"], "ledger_script").map(String::from) else {
                    self.dlog(&lead, &format!("relay for worktree {} skipped: no runtime.globals.ledger_script", pystr(&e["path"])), "declare.relay");
                    continue;
                };
                let argv: Vec<String> = [&self.python, &ledger, "relay", "--from", "herdr-declare", "--to", &lead, "--text", &text]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                let env = vec![("ORCH_CONFIG".to_string(), gs(self.cfg, "_path").unwrap_or("").to_string())];
                let ok = run_proc(&argv, Some(&env), 120).0 == 0;
                if let Some(slot) = st.agent_mut(&lead).and_then(|r| r["inherited"].get_mut(i)) {
                    obj(slot).insert("relayed".into(), Value::Bool(ok));
                }
                self.dlog(
                    &lead,
                    &format!("relay for worktree {} {}", pystr(&e["path"]), if ok { "sent" } else { "FAILED, retry next run" }),
                    "declare.relay",
                );
                let _ = save_state(&self.state_path, st, self.sup.now); // a crash must not send the same relay twice
            }
        }
    }

    /// Every apply: inherited and orphan worktrees that became clean are deleted; gone ones are dropped.
    fn recheck_held(&mut self, st: &mut State) {
        let mut holders: Vec<Option<String>> = st.agent_names().into_iter().map(Some).collect();
        holders.push(None);
        let orphans: Vec<Value> = st.orphans_mut().clone();
        for e in &orphans {
            if self.fresh.contains(gs(e, "path").unwrap_or("")) {
                self.needs.push(format!(
                    "! worktree {} from {} has unmerged work, no lead",
                    basename(gs(e, "path").unwrap_or("")),
                    pystr(&e["from"])
                ));
            }
        }
        for lead in holders {
            let entries: Vec<Value> = match &lead {
                Some(l) => st.agent(l).and_then(|r| r.get("inherited")).and_then(Value::as_array).cloned().unwrap_or_default(),
                None => st.orphans_mut().clone(),
            };
            for e in entries {
                let path = gs(&e, "path").unwrap_or("").to_string();
                if self.fresh.contains(&path) {
                    continue;
                }
                let s = self.wt_status(&e);
                let name = basename(&path);
                let from = pystr(&e["from"]);
                let mut drop_it = false;
                match s {
                    None => {
                        drop_it = true;
                        self.out(&format!("= worktree {name} is gone, record dropped"));
                    }
                    Some(s) if s.is_clean() => {
                        self.say("-", &format!("worktree {name} (clean, was {from}'s)"));
                        if !self.apply || self.remove_worktree(&e, &from) {
                            drop_it = true;
                        }
                    }
                    Some(s) => match &lead {
                        Some(l) => {
                            if !self.apply {
                                self.out(&format!("= worktree {name} still held by {l} ({})", s.describe()));
                            }
                        }
                        None => self.needs.push(format!("! worktree {name} from {from} ({}), no lead", s.describe())),
                    },
                }
                if drop_it {
                    match &lead {
                        Some(l) => {
                            if let Some(a) = st.agent_mut(l).and_then(|r| r.get_mut("inherited")).and_then(Value::as_array_mut) {
                                remove_first(a, &e);
                            }
                        }
                        None => remove_first(st.orphans_mut(), &e),
                    }
                }
            }
        }
    }

    // ---------- schedules, skills, workspaces ----------
    fn drop_schedules(&mut self, st: &mut State) {
        let want: BTreeSet<String> =
            self.cfg["schedule"].as_array().into_iter().flatten().filter_map(|s| gs(s, "id").map(String::from)).collect();
        let gone: Vec<String> = st.section("schedules").keys().filter(|s| !want.contains(*s)).cloned().collect();
        for sid in gone {
            let m = gs(&st.section("schedules")[&sid], "marker").unwrap_or("").to_string();
            self.say("-", &format!("schedule {sid} (marker {} cleared)", basename(&m)));
            if self.apply {
                let _ = std::fs::remove_file(&m);
                self.dlog("co-ceo", &format!("schedule {sid} removed from manifest, marker cleared"), "declare.schedule");
            }
            st.section_mut("schedules").shift_remove(&sid);
        }
    }

    /// Symlinks for declared skills (`kind = "skill"`, dirs under .claude/skills) or subagents (files under
    /// .claude/agents). The text of the lines is declare.py's `skills()` with the noun swapped.
    fn link_set(&mut self, st: &mut State, kind: &str, want: IndexMap<String, PathBuf>) {
        let sect = format!("{kind}s");
        let (dirname, ext, what) = if kind == "skill" { ("skills", "", "directory") } else { ("agents", ".md", "file") };
        if kind == "subagent" && want.is_empty() && !st.has_section("subagents") {
            return;
        }
        let rule = format!("declare.{kind}");
        let rootp = PathBuf::from(&self.root);
        let d = rootp.join(".claude").join(dirname);
        let rel = |n: &str| format!(".claude/{dirname}/{n}{ext}");
        for (name, src) in &want {
            let link = d.join(format!("{name}{ext}"));
            let target = relpath(src, &d);
            let is_link = std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink());
            if is_link {
                let rl = std::fs::read_link(&link).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
                if realpath(&link) == realpath(src) {
                    if !st.section(&sect).contains_key(name) {
                        st.section_mut(&sect).insert(name.clone(), json!({"link": rel(name), "target": rl}));
                        self.say("=", &format!("adopt {kind} {name} (link {rl})"));
                    }
                } else {
                    self.say("!", &format!("{kind} {name}: {} points at {rl}, left", rel(name)));
                }
            } else if std::fs::symlink_metadata(&link).is_ok() {
                let hint = " (move it into the declared source)";
                self.say("!", &format!("{kind} {name}: {} is a real {what}, left{hint}", rel(name)));
            } else if !(if kind == "skill" { src.is_dir() } else { src.is_file() }) {
                self.say("!", &format!("{kind} {name}: source {} is missing", relpath(src, &rootp)));
            } else {
                self.say("+", &format!("{kind} {name} (link {} -> {target})", rel(name)));
                if self.apply {
                    let _ = std::fs::create_dir_all(&d);
                    if let Err(e) = std::os::unix::fs::symlink(&target, &link) {
                        self.say("!", &format!("{kind} {name}: cannot link {} ({e})", rel(name)));
                        continue;
                    }
                    st.section_mut(&sect).insert(name.clone(), json!({"link": rel(name), "target": target}));
                    self.dlog("co-ceo", &format!("{kind} link {name} created"), &rule);
                }
            }
        }
        let gone: Vec<String> = st.section(&sect).keys().filter(|s| !want.contains_key(*s)).cloned().collect();
        for name in gone {
            let rec_link = gs(&st.section(&sect)[&name], "link").unwrap_or("").to_string();
            let link = rootp.join(&rec_link);
            if std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
                self.say("-", &format!("{kind} {name} (link removed)"));
                if self.apply {
                    let _ = std::fs::remove_file(&link);
                    self.dlog("co-ceo", &format!("{kind} link {name} removed"), &rule);
                }
            } else {
                self.say("!", &format!("{kind} {name}: {rec_link} is not a symlink, left, record dropped"));
            }
            st.section_mut(&sect).shift_remove(&name);
        }
    }

    /// Only workspaces this tool created, with no declared agent in the bucket and no panes left.
    fn close_empty_workspaces(&mut self, st: &mut State) {
        let buckets: BTreeSet<String> = self.agents.values().filter_map(|a| gs(a, "bucket").map(String::from)).collect();
        for (label, w) in st.section("workspaces") {
            if buckets.contains(&label) || gs(&w, "origin") != Some("created") {
                continue;
            }
            let id = gs(&w, "id").unwrap_or("").to_string();
            let ws = self.workspaces().unwrap_or_default().into_iter().find(|x| gs(x, "workspace_id") == Some(id.as_str()));
            match ws {
                None => {
                    st.section_mut("workspaces").shift_remove(&label);
                }
                Some(ws) if ws.get("pane_count").and_then(Value::as_i64).unwrap_or(1) == 0 => {
                    self.say("-", &format!("workspace {label} ({id}, empty, created by herdr-declare)"));
                    if self.apply && self.client.workspace_close(&id).is_ok() {
                        self.dlog("co-ceo", &format!("workspace {label} closed"), "declare.workspace");
                        st.section_mut("workspaces").shift_remove(&label);
                    }
                }
                Some(_) => {}
            }
        }
    }

    // ---------- plan-only sections ----------
    fn print_tree(&self) {
        let mut kids: IndexMap<Option<String>, Vec<String>> = IndexMap::new();
        for (n, p) in &self.hier {
            kids.entry(p.clone()).or_default().push(n.clone());
        }
        fn walk(d: &Declare, kids: &IndexMap<Option<String>, Vec<String>>, n: &str, depth: usize) {
            let a = d.agents.get(n).or_else(|| d.builtin.get(n)).copied().unwrap_or(&Value::Null);
            let mut tags: Vec<String> = Vec::new();
            if a.get("enabled") == Some(&Value::Bool(false)) {
                tags.push("off".into());
            }
            if d.builtin.contains_key(n) {
                tags.push("built-in".into());
            }
            if a.get("supervised") == Some(&Value::Bool(false)) {
                tags.push("hand-driven".into());
            }
            if a.get("approvals").is_some() {
                tags.push(format!("approvals: {}", pystr(&a["approvals"])));
            }
            let suffix = if tags.is_empty() { String::new() } else { format!(" [{}]", tags.join(", ")) };
            outln(&format!("{}{n}{suffix}", "  ".repeat(depth)));
            for c in kids.get(&Some(n.to_string())).into_iter().flatten() {
                walk(d, kids, c, depth + 1);
            }
        }
        self.out("hierarchy");
        for r in kids.get(&None).into_iter().flatten() {
            walk(self, &kids, r, 1);
        }
        let loops = self.cfg["loop"].as_array().cloned().unwrap_or_default();
        self.out(if loops.is_empty() { "loops (none)" } else { "loops" });
        for lp in &loops {
            let off = if get_truthy(lp, "enabled", true) { "" } else { " [off]" };
            self.out(&format!(
                "  {}@{} every {} skill {}{off}",
                pystr(&lp["id"]),
                pystr(&lp["agent"]),
                pystr(&lp["every"]),
                pystr(&lp["skill"])
            ));
        }
        // sections for the Phase 0 keys, printed only when the key exists
        let subs = self.manifest.subagents();
        if !subs.is_empty() {
            self.out("subagents");
            for (n, p) in &subs {
                self.out(&format!("  {n} <- {}", relpath(p, Path::new(&self.root))));
            }
        }
        let worlds = self.manifest.worlds();
        if !worlds.is_empty() {
            self.out("worlds");
            for w in &worlds {
                self.out(&format!("  {} cwd {}", w.name, w.cwd));
            }
        }
        let jobs = self.manifest.jobs();
        if !jobs.is_empty() {
            self.out("jobs");
            for j in &jobs {
                self.out(&format!("  {} ({}, every {})", j.id, j.runner, j.interval.as_deref().unwrap_or("-")));
            }
        }
        let keys = self.manifest.keys();
        if !keys.is_empty() {
            self.out("keys");
            for k in &keys {
                self.out(&format!("  {} {}", k.action, k.key));
            }
        }
        self.out("changes");
    }

    fn loop_removals(&mut self) {
        let on: BTreeSet<(String, String)> = self.cfg["loop"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|lp| get_truthy(lp, "enabled", true))
            .map(|lp| (gs(lp, "id").unwrap_or("").to_string(), gs(lp, "agent").unwrap_or("").to_string()))
            .collect();
        let markers = self.sup.loop_markers();
        for (lid, agent) in markers.keys().filter(|k| !on.contains(*k)) {
            self.say("-", &format!("loop {lid}@{agent} (CronDelete sent to the session, marker cleared)"));
        }
    }

    // ---------- renamed_from / merged_from ----------
    /// Renames to run: a declared agent that is not recorded yet, with exactly one `renamed_from` source recorded.
    /// More than one recorded source for one target is an error (two records cannot become one).
    fn plan_renames(&self, st: &State) -> Result<Vec<Rename>, Vec<String>> {
        let mut v = Vec::new();
        let mut errs = Vec::new();
        for a in self.manifest.agents() {
            if st.agent(&a.name).is_some() {
                continue;
            }
            let mut srcs: Vec<&String> = Vec::new();
            for old in &a.renamed_from {
                if st.agent(old).is_some() && !srcs.contains(&old) {
                    srcs.push(old);
                }
            }
            match srcs.len() {
                0 => {}
                1 => v.push(Rename { old: srcs[0].clone(), new: a.name.clone() }),
                _ => errs.push(format!(
                    "agent {}: renamed_from has more than one source recorded in state.json ({}); keep one",
                    a.name,
                    srcs.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                )),
            }
        }
        // two targets for one source cannot happen past manifest validation, but a state check is cheap
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for r in &v {
            if !seen.insert(r.old.as_str()) {
                errs.push(format!("agent {}: renamed_from {} is claimed by more than one agent", r.new, r.old));
            }
        }
        if errs.is_empty() { Ok(v) } else { Err(errs) }
    }

    /// Rename the live agent (and its tab label), then move the record in place. The state is written before herdr is
    /// touched (the old record carries `rename_pending`) and again after both renames worked, so a crash or a herdr
    /// error never leaves a second session or a lost record. Err = nothing moved, the old record stays pending.
    fn apply_rename(&mut self, st: &mut State, r: &Rename) -> Result<(), String> {
        let now = iso(self.sup.now);
        obj(st.agent_mut(&r.old).expect("old record"))
            .insert("rename_pending".into(), json!({"to": r.new, "since": now}));
        self.save(st).map_err(|e| format!("cannot write state.json ({e})"))?;
        let rec = st.agent(&r.old).cloned().unwrap_or_default();
        let old_info = self.client.agent_get(&r.old).map_err(|e| format!("herdr: {e}"))?;
        let new_info = self.client.agent_get(&r.new).map_err(|e| format!("herdr: {e}"))?;
        match (&old_info, &new_info) {
            (Some(_), Some(_)) => return Err(format!("both {} and {} have a live session", r.old, r.new)),
            (None, Some(n)) => {
                // herdr already renamed it (an earlier run died before saving): only adopt it when it is the same pane
                if gs(&rec, "pane_id").filter(|p| !p.is_empty()).is_some_and(|p| p != n.pane_id) {
                    return Err(format!("{} is live in another pane than the recorded {}", r.new, pystr(&rec["pane_id"])));
                }
            }
            (Some(_), None) => self.client.agent_rename(&r.old, &r.new).map_err(|e| format!("agent.rename: {e}"))?,
            (None, None) => {}
        }
        self.forget();
        // the tab label follows (close_tab only closes a tab labelled with the agent name)
        let tid = gs(&rec, "tab_id").filter(|t| !t.is_empty()).map(String::from);
        let ws = gs(&rec, "workspace_id").filter(|t| !t.is_empty()).map(String::from);
        if let (Some(tid), Some(ws)) = (tid, ws) {
            let tabs = self.tabs(&ws).ok_or_else(|| "herdr: tab.list failed".to_string())?;
            if tabs.iter().any(|t| gs(t, "tab_id") == Some(tid.as_str()) && gs(t, "label") == Some(r.old.as_str())) {
                self.client
                    .call("tab.rename", json!({"tab_id": tid, "label": r.new}))
                    .map_err(|e| format!("tab.rename: {e}"))?;
                self.forget();
            }
        }
        self.dlog(&r.new, &format!("agent renamed from {}", r.old), "declare.rename");
        // the record keeps its position in the map
        let old_agents = st.section("agents");
        let mut moved = Map::new();
        for (k, v) in old_agents {
            if k == r.old {
                let mut rec = v.clone();
                obj(&mut rec).shift_remove("rename_pending");
                let fmt = obj(&mut rec).entry("former_names").or_insert_with(|| json!([]));
                if let Some(a) = fmt.as_array_mut() {
                    a.push(Value::String(r.old.clone()));
                }
                moved.insert(r.new.clone(), rec);
            } else {
                moved.insert(k, v);
            }
        }
        st.0.insert("agents".into(), Value::Object(moved));
        // loop markers follow the name
        for ((lid, agent), path) in self.sup.loop_markers() {
            if agent != r.old {
                continue;
            }
            let np = format!("{}/loop-{lid}@{}.json", self.sup.sup, r.new);
            if std::fs::rename(&path, &np).is_ok() {
                let loops = st.section("loops");
                let mut nl = Map::new();
                for (k, v) in loops {
                    if k == format!("{lid}@{}", r.old) {
                        nl.insert(format!("{lid}@{}", r.new), json!({"marker": np}));
                    } else {
                        nl.insert(k, v);
                    }
                }
                st.0.insert("loops".into(), Value::Object(nl));
            }
        }
        self.save(st).map_err(|e| format!("cannot write state.json ({e})"))
    }

    fn save(&self, st: &mut State) -> std::io::Result<()> {
        save_state(&self.state_path, st, self.sup.now)
    }

    // ---------- the run ----------
    pub fn execute(&mut self) -> i32 {
        let loaded = match load_state(&self.state_path) {
            Ok(s) => s,
            Err(StateError(msg)) => {
                eprintln!("declare: {msg}; nothing deleted");
                return 1;
            }
        };
        let adopt = loaded.is_none();
        let mut st = loaded.unwrap_or_else(|| new_state(self.sup.now));
        let mut lines: Vec<(String, String)> = Vec::new(); // renamed_from / merged_from lines, printed after the tree
        let mut skip_removed: BTreeSet<String> = BTreeSet::new();
        let renames = match self.plan_renames(&st) {
            Ok(r) => r,
            Err(errs) => {
                eprintln!("declare: invalid manifest, nothing deleted:\n{}", errs.join("\n"));
                return 1;
            }
        };
        for r in &renames {
            lines.push(("~".into(), format!("agent {} -> {} (renamed in place)", r.old, r.new)));
            skip_removed.insert(r.old.clone());
            self.sup.skip.insert(r.new.clone()); // lifted again below when the rename worked
        }
        let mut merged_notes: Vec<(String, String)> = Vec::new();
        for a in self.manifest.agents() {
            for old in &a.merged_from {
                if st.agent(old).is_none() || self.agents.contains_key(old) {
                    continue;
                }
                lines.push(("~".into(), format!("agent {old} merged into {} (ledger items move, no session touched)", a.name)));
                merged_notes.push((old.clone(), a.name.clone()));
                let rec = st.agent(old).cloned().unwrap_or_default();
if self.sup.coceo.is_none() {
                    self.sup.coceo = self.sup.find_coceo(); // the found coordinator counts as hand-driven too
                }
                                let coceo_names = self.sup.g()["coceo_names"].as_array().is_some_and(|c| c.iter().any(|x| x.as_str() == Some(old)));
                if rec.get("supervised") == Some(&Value::Bool(false))
                    || matches!(gs(&rec, "role"), Some("lead" | "coordinator"))
                    || coceo_names
                    || self.sup.coceo.as_deref() == Some(old.as_str())
                {
                    skip_removed.insert(old.clone());
                }
            }
        }
        // a record whose rename is pending but no longer declared: its session may live under either name, never delete
        for n in st.agent_names() {
            if !self.agents.contains_key(&n) && !skip_removed.contains(&n) {
                if let Some(to) = st.agent(&n).and_then(|r| r.get("rename_pending")).and_then(|p| gs(p, "to")) {
                    lines.push(("!".into(), format!("agent {n}: rename to {to} is pending and no longer declared, not deleted")));
                    skip_removed.insert(n);
                }
            }
        }
        let removed: Vec<String> =
            st.agent_names().into_iter().filter(|n| !self.agents.contains_key(n) && !skip_removed.contains(n)).collect();
        let mut reports: IndexMap<String, Option<String>> = st
            .agents()
            .iter()
            .map(|(n, r)| (n.clone(), gs(r, "reports_to").map(String::from)))
            .collect();
        for (n, p) in &self.hier {
            reports.insert(n.clone(), p.clone());
        }
        if !self.apply {
            self.print_tree();
        }
        for (m, t) in &lines {
            self.say(m, t);
        }
        if self.apply {
            for (old, new) in &merged_notes {
                self.say("!", &format!("merged_from {old} -> {new}: ledger reassign is Phase 1, nothing moved"));
            }
        }
        let names: Vec<String> = self.agents.keys().cloned().collect();
        let mut before = Before { agents: BTreeSet::new(), ws: BTreeSet::new() };
        for n in names {
            if self.sup.agent(&n).is_some() {
                before.agents.insert(n);
            }
        }
        for w in self.workspaces().unwrap_or_default() {
            if let Some(l) = gs(&w, "label") {
                before.ws.insert(l.to_string());
            }
        }
        if removed.len() > GATE && !self.yes {
            self.say("!", &format!("{} agent deletions ({}), rerun with --yes", removed.len(), removed.join(", ")));
            if self.apply {
                self.dlog(
                    "co-ceo",
                    &format!("mass delete gate: {} agent removals need --yes, nothing done", removed.len()),
                    "declare.guard",
                );
                self.sup.alert(
                    "declare-guard",
                    &format!(
                        "[herdr-declare] {} agent removals wait for --yes: {}. Nothing was deleted.",
                        removed.len(),
                        removed.join(", ")
                    ),
                );
                return 3;
            }
        }
        if self.apply {
            // after the gate, so a gate stop leaves herdr and state.json as they were; each rename saves state itself
            for r in &renames {
                match self.apply_rename(&mut st, r) {
                    Ok(()) => {
                        self.sup.skip.remove(&r.new);
                    }
                    Err(e) => self.say(
                        "!",
                        &format!("agent {}: rename to {} failed ({e}), kept as pending, nothing deleted", r.old, r.new),
                    ),
                }
            }
        }
        self.start_step();
        self.sup.run_all();
        self.refresh(&mut st, adopt, &before);
        self.loop_removals();
        if !removed.is_empty() {
            if self.workspaces().is_none() {
                self.say("!", "herdr is not answering: agent deletions skipped this run");
            } else {
                self.delete_agents(&mut st, &removed, &reports);
            }
        }
        self.recheck_held(&mut st);
        self.relay_pending(&mut st);
        self.drop_schedules(&mut st);
        let skills = self.manifest.declared_skills();
        self.link_set(&mut st, "skill", skills);
        let subs = self.manifest.subagents();
        self.link_set(&mut st, "subagent", subs);
        self.agent_subagents_step(&mut st);
        self.queue_step(&mut st);
        self.hooks_step(&mut st);
        self.keys_step(&mut st);
        self.jobs_step(&mut st);
        self.plugin_step(&mut st);
        self.machines_step(&mut st);
        self.forget();
        if self.apply {
            self.close_empty_workspaces(&mut st);
            self.refresh(&mut st, false, &before); // agents the supervisor just started become records (origin created)
            if let Err(e) = save_state(&self.state_path, &mut st, self.sup.now) {
                eprintln!("declare: cannot write {}: {e}", self.state_path.display());
                return 1;
            }
        }
        if !self.apply {
            if !self.needs.is_empty() {
                self.out("needs the owner");
                for line in &self.needs {
                    self.out(&format!("  {line}"));
                }
            }
            self.out("supervisor (dry)");
            for line in &self.sup.lines {
                self.out(&format!("  {line}"));
            }
        } else {
            for line in &self.needs {
                self.out(line);
            }
        }
        let c = self.counts;
        let mode = if adopt { "adopt (no state.json yet)" } else { "state.json" };
        self.out(&format!(
            "{}: {} create, {} update, {} delete [{mode}]",
            if self.apply { "apply" } else { "plan" },
            c[0],
            c[1],
            c[2]
        ));
        0
    }
}

fn list_of(r: &Value, key: &str) -> Vec<Value> {
    r.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}
