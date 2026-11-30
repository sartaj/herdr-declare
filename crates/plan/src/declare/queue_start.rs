//! Apply steps for the owner queue's tab, for `start:` (agents apply launches itself) and for per-agent subagent
//! links in worktrees. Like the other steps, every write sits behind `self.apply`; `plan` prints the same lines.
use super::*;
use hd_herdr::cli_run;

fn find_key(v: &Value, k: &str) -> Option<String> {
    match v {
        Value::Object(o) => match o.get(k) {
            Some(Value::String(s)) => Some(s.clone()),
            _ => o.values().find_map(|x| find_key(x, k)),
        },
        Value::Array(a) => a.iter().find_map(|x| find_key(x, k)),
        _ => None,
    }
}

fn shq(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=:@".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

struct NewTab {
    pane: String,
}

impl<'a> Declare<'a> {
    /// A new tab labelled `tab` in the workspace labelled `ws` (the workspace is created when missing). argv only.
    fn open_tab(&mut self, ws: &str, tab: &str, cwd: &str) -> Result<NewTab, String> {
        let (rc, out) = match self.ws_id(ws) {
            Some(id) => cli_run(&["tab", "create", "--workspace", &id, "--cwd", cwd, "--label", tab]),
            None => cli_run(&["workspace", "create", "--label", ws, "--cwd", cwd]),
        };
        if rc != 0 {
            return Err(format!("herdr tab create failed (rc={rc}): {}", out.trim()));
        }
        let v: Value = serde_json::from_str(out.trim()).map_err(|_| format!("unreadable herdr output: {}", out.trim()))?;
        let pane = find_key(&v, "pane_id").ok_or("herdr output has no pane_id")?;
        if let Some(tid) = find_key(&v, "tab_id") {
            // a fresh workspace's first tab carries herdr's default label
            let _ = self.client.call("tab.rename", json!({"tab_id": tid, "label": tab}));
        }
        self.forget();
        Ok(NewTab { pane })
    }

    // ---------- queue tab ----------
    /// The declared tab that runs `queue tui`, created when missing.
    pub(super) fn queue_step(&mut self, st: &mut State) {
        let q = self.manifest.queue();
        let Some((wsl, name)) = q.tab.clone().filter(|_| q.enabled) else { return };
        let Some(_) = self.workspaces() else {
            self.say("!", "queue tab: herdr is not answering, skipped");
            return;
        };
        let ws = self.ws_id(&wsl);
        let have = ws.as_ref().and_then(|w| self.tabs(w)).is_some_and(|tabs| tabs.iter().any(|t| gs(t, "label") == Some(name.as_str())));
        if have {
            return;
        }
        self.say("+", &format!("queue tab {name} in {wsl} (runs queue tui)"));
        if !self.apply {
            return;
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("herdr-declare"));
        let cmd = format!("{} --root {} queue tui", shq(&exe.to_string_lossy()), shq(&self.root));
        let tab = match self.open_tab(&wsl, &name, &self.root.clone()) {
            Ok(t) => t,
            Err(e) => {
                self.say("!", &format!("queue tab {name}: {e}"));
                return;
            }
        };
        let (rc, out) = cli_run(&["pane", "run", &tab.pane, &cmd]);
        if rc != 0 {
            self.say("!", &format!("queue tab {name}: pane run failed (rc={rc}): {}", out.trim()));
            return;
        }
        st.section_mut("queue").insert("tab".into(), json!({"workspace": wsl, "name": name, "origin": "created"}));
        self.dlog("co-ceo", &format!("queue tab {name} created in {wsl}"), "declare.queue");
    }

    // ---------- start ----------
    /// Start declared agents that have a `start:` block and no live session. Runs before the supervisor so a started
    /// front agent is found by it.
    pub(super) fn start_step(&mut self) {
        for a in self.manifest.agents() {
            let Some(sp) = a.spec.get("start").filter(|s| s.is_object()).cloned() else { continue };
            if a.builtin || a.machine.is_some() || !self.agents.contains_key(&a.name) {
                continue;
            }
            let name = a.name.clone();
            if a.spec.get("enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            if self.sup.skip.contains(&name) {
                continue;
            }
            if let Some(why) = self.sup.rename_blocked(&name) {
                self.say("!", &format!("agent {name}: start skipped, rename pending: {why}"));
                continue;
            }
            match self.client.agent_get(&name) {
                Ok(Some(_)) => continue,
                Ok(None) => {}
                Err(e) => {
                    self.say("!", &format!("agent {name}: herdr did not answer ({e}), start retried next run"));
                    continue;
                }
            }
            self.start_agent(&name, &a.spec, &sp);
        }
    }

    fn start_agent(&mut self, name: &str, spec: &Value, sp: &Value) {
        let kind = gs(sp, "kind").unwrap_or("claude").to_string();
        let ws = gs(spec, "bucket")
            .map(String::from)
            .or_else(|| self.manifest.doc.get("workspace").and_then(|w| w.get("name")).and_then(|n| n.as_str()).map(String::from));
        let Some(ws) = ws else {
            self.say("!", &format!("agent {name}: start needs a bucket (workspace label) or a manifest workspace name"));
            return;
        };
        let mut args: Vec<String> = sp.get("args").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
        if let Some(pm) = gs(sp, "permission_mode").or_else(|| gs(spec, "permission_mode")).filter(|_| kind == "claude") {
            args.extend(["--permission-mode".to_string(), pm.to_string()]);
        }
        let prompt = match gs(sp, "prompt_file") {
            None => None,
            Some(f) => {
                let p = Path::new(f);
                let p = if p.is_absolute() { p.to_path_buf() } else { Path::new(&self.root).join(p) };
                match std::fs::read_to_string(&p) {
                    Ok(t) if !t.trim().is_empty() => Some(t),
                    Ok(_) => {
                        self.say("!", &format!("agent {name}: prompt_file {} is empty, started without a prompt", p.display()));
                        None
                    }
                    Err(e) => {
                        self.say("!", &format!("agent {name}: cannot read prompt_file {} ({e}), not started", p.display()));
                        return;
                    }
                }
            }
        };
        // a tab already named for the agent: reuse it when it holds one plain pane, leave it alone when an agent runs there
        let ws_id = self.ws_id(&ws);
        let mut reuse: Option<String> = None;
        if let Some(w) = &ws_id {
            let tab = self.tabs(w).unwrap_or_default().into_iter().find(|t| gs(t, "label") == Some(name));
            if let Some(tab) = tab {
                let panes: Vec<Value> =
                    self.panes(w).unwrap_or_default().into_iter().filter(|p| p.get("tab_id") == tab.get("tab_id")).collect();
                if panes.iter().any(|p| p.get("agent").is_some_and(truthy)) {
                    self.say("!", &format!("agent {name}: tab {name} already runs an agent under another name, not started"));
                    return;
                }
                if panes.len() == 1 {
                    reuse = gs(&panes[0], "pane_id").map(String::from);
                }
            }
        }
        let branch = format!("emp/{name}");
        let cwd = self.worktrees().get(&branch).cloned().unwrap_or_else(|| self.root.clone());
        self.say("+", &format!("start agent {name} ({kind}{} in {ws}/{name})", if args.is_empty() { String::new() } else { format!(" {}", args.join(" ")) }));
        if !self.apply {
            return;
        }
        let pane = match reuse {
            Some(p) => p,
            None => match self.open_tab(&ws, name, &cwd) {
                Ok(t) => t.pane,
                Err(e) => {
                    self.say("!", &format!("agent {name}: {e}"));
                    return;
                }
            },
        };
        let mut argv: Vec<String> =
            ["agent", "start", name, "--kind", &kind, "--pane", &pane, "--timeout", "60000"].map(String::from).to_vec();
        argv.push("--".into());
        argv.extend(args);
        // the first prompt is sent once the agent is up: herdr refuses multi-line agent arguments
        let send_after = prompt;
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let (rc, out) = cli_run(&refs);
        self.forget();
        if rc != 0 {
            let why = out.trim().lines().next().unwrap_or("").to_string();
            if matches!(self.client.agent_get(name), Ok(Some(_))) {
                // registered but not ready (for example a trust dialog): it is running, the prompt is not sent
                self.say("!", &format!("agent {name}: started but not ready ({why}); first prompt not sent"));
                self.sup.messaged.insert(name.to_string());
                self.dlog(name, "started, not ready", "declare.start");
            } else {
                self.say("!", &format!("agent {name}: herdr agent start failed (rc={rc}): {why}"));
                self.dlog(name, "start failed", "declare.start");
            }
            return;
        }
        if let Some(t) = send_after {
            if let Err(e) = self.client.agent_prompt(name, &t) {
                self.say("!", &format!("agent {name}: started, first prompt not sent ({e})"));
            }
        }
        self.sup.messaged.insert(name.to_string());
        self.dlog(name, &format!("started ({kind})"), "declare.start");
    }

    // ---------- per-agent subagent links ----------
    /// `.claude/agents/<sub>.md` inside each agent's own worktree, for the subagents the agent lists. Links this run
    /// created are recorded under `agent_subagents`, and only those are ever removed. The repo root's links stay
    /// with the top-level `subagents` step.
    pub(super) fn agent_subagents_step(&mut self, st: &mut State) {
        let subs = self.manifest.subagents();
        let mut want: IndexMap<String, (PathBuf, PathBuf)> = IndexMap::new(); // key -> (link, source)
        for a in self.manifest.agents() {
            if a.subagents.is_empty() {
                continue;
            }
            let wt = st.agent(&a.name).and_then(|r| r.get("worktree")).and_then(|w| gs(w, "path")).map(PathBuf::from);
            let Some(wt) = wt.filter(|w| w.is_dir() && w != Path::new(&self.root)) else { continue };
            for s in &a.subagents {
                if let Some(src) = subs.get(s) {
                    want.insert(format!("{}/{s}", a.name), (wt.join(".claude/agents").join(format!("{s}.md")), src.clone()));
                }
            }
        }
        if want.is_empty() && !st.has_section("agent_subagents") {
            return;
        }
        for (key, (link, src)) in &want {
            let dir = link.parent().unwrap_or(Path::new(".")).to_path_buf();
            let target = relpath(src, &dir);
            let shown = link.display().to_string();
            if let Ok(m) = std::fs::symlink_metadata(link) {
                if m.file_type().is_symlink() && realpath(link) == realpath(src) {
                    if !st.section("agent_subagents").contains_key(key) {
                        st.section_mut("agent_subagents").insert(key.clone(), json!({"link": shown, "target": target}));
                    }
                } else {
                    self.say("!", &format!("subagent {key}: {shown} exists and is not our link, left"));
                }
                continue;
            }
            if !src.is_file() {
                self.say("!", &format!("subagent {key}: source {} is missing", src.display()));
                continue;
            }
            self.say("+", &format!("subagent {key} (link {shown} -> {target})"));
            if self.apply {
                let _ = std::fs::create_dir_all(&dir);
                match std::os::unix::fs::symlink(&target, link) {
                    Ok(()) => {
                        st.section_mut("agent_subagents").insert(key.clone(), json!({"link": shown, "target": target}));
                    }
                    Err(e) => self.say("!", &format!("subagent {key}: cannot link {shown} ({e})")),
                }
            }
        }
        let gone: Vec<String> = st.section("agent_subagents").keys().filter(|k| !want.contains_key(*k)).cloned().collect();
        for key in gone {
            self.drop_agent_link(st, &key);
        }
    }

    /// Remove one recorded link (only when it is still a symlink) and forget it.
    fn drop_agent_link(&mut self, st: &mut State, key: &str) {
        let link = st.section("agent_subagents").get(key).and_then(|v| gs(v, "link")).map(String::from).unwrap_or_default();
        if std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()) {
            self.say("-", &format!("subagent {key} (link removed)"));
            if self.apply {
                let _ = std::fs::remove_file(&link);
            }
        }
        if self.apply || !Path::new(&link).exists() {
            st.section_mut("agent_subagents").shift_remove(key);
        }
    }

    /// Before an agent's worktree is retired: our links would count as untracked files and keep it from being deleted.
    pub(super) fn drop_agent_links(&mut self, st: &mut State, agent: &str) {
        let prefix = format!("{agent}/");
        let keys: Vec<String> = st.section("agent_subagents").keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
        for k in keys {
            self.drop_agent_link(st, &k);
        }
    }
}
