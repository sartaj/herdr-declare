//! The apply steps that follow `skills` and `subagents`: `hooks`, `keys`, `jobs` and `plugin` (contract 4, 7.7, 8).
//! Each is a no-op without its manifest key (and without a record of an earlier one). `plan` runs the same code
//! and only prints: every write sits behind `self.apply`.
use super::*;
use hd_extras as ex;
use hd_manifest::Mode;
use hd_policy as hp;

/// `<home>/Library/LaunchAgents`, or `HERDR_DECLARE_LAUNCHAGENTS`.
fn launch_agents_dir() -> PathBuf {
    if let Some(d) = std::env::var("HERDR_DECLARE_LAUNCHAGENTS").ok().filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    let home = std::env::var("HERDR_DECLARE_HOME").ok().filter(|v| !v.is_empty()).or_else(|| std::env::var("HOME").ok());
    PathBuf::from(home.unwrap_or_default()).join("Library/LaunchAgents")
}

/// `60s`, `5m`, `1h` in seconds.
fn interval_secs(s: &str) -> Option<u64> {
    let n: u64 = s.get(..s.len().checked_sub(1)?)?.parse().ok()?;
    Some(n * match s.chars().last()? {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => return None,
    })
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

struct PlistSpec<'j> {
    label: &'j str,
    command: &'j [String],
    env: &'j IndexMap<String, String>,
    every: Option<u64>,
    out_log: String,
    err_log: String,
}

fn render_plist(p: &PlistSpec) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    s += &format!("    <key>Label</key>\n    <string>{}</string>\n", xml(p.label));
    s += "    <key>ProgramArguments</key>\n    <array>\n";
    for a in p.command {
        s += &format!("        <string>{}</string>\n", xml(a));
    }
    s += "    </array>\n";
    if !p.env.is_empty() {
        s += "    <key>EnvironmentVariables</key>\n    <dict>\n";
        for (k, v) in p.env {
            s += &format!("        <key>{}</key>\n        <string>{}</string>\n", xml(k), xml(v));
        }
        s += "    </dict>\n";
    }
    if let Some(n) = p.every {
        s += &format!("    <key>StartInterval</key>\n    <integer>{n}</integer>\n");
    }
    s += "    <key>RunAtLoad</key>\n    <true/>\n";
    s += &format!("    <key>StandardOutPath</key>\n    <string>{}</string>\n", xml(&p.out_log));
    s += &format!("    <key>StandardErrorPath</key>\n    <string>{}</string>\n", xml(&p.err_log));
    s += "</dict>\n</plist>\n";
    s
}

/// The `*.plist` in `dir` whose Label is `label` (the file name need not match).
fn find_plist(dir: &Path, label: &str) -> Option<PathBuf> {
    let want = format!("<string>{}</string>", xml(label));
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "plist"))
        .collect();
    names.sort();
    names.into_iter().find(|p| {
        let Ok(t) = std::fs::read_to_string(p) else { return false };
        t.find("<key>Label</key>").is_some_and(|i| t[i + 16..].trim_start().starts_with(&want))
    })
}

fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

impl<'a> Declare<'a> {
    // ---------- hooks (7.7) ----------
    /// Our hook entries in each agent's `<worktree>/.claude/settings.local.json`, per its approval policy.
    pub(super) fn hooks_step(&mut self, st: &mut State) {
        let bin = std::env::current_exe().unwrap_or_default();
        let repo = PathBuf::from(&self.root);
        for a in self.manifest.agents() {
            if a.builtin {
                continue;
            }
            let Some(rec) = st.agent(&a.name) else { continue }; // not created yet: nothing to render into
            let mode = a.approvals.as_deref().and_then(|p| self.manifest.policy_for(p)).map_or(Mode::Off, |p| p.hooks);
            let wt = rec.get("worktree").and_then(|w| gs(w, "path")).map(String::from);
            let Some(wt) = wt.filter(|w| Path::new(w).is_dir()) else {
                if mode != Mode::Off {
                    let why = if rec.get("worktree").is_some_and(|w| !w.is_null()) { "worktree is missing" } else { "no worktree" };
                    self.say("!", &format!("hooks {}: {why}, not rendered", a.name));
                }
                continue;
            };
            let res = if self.apply {
                hp::render_hooks_mode(&a.name, Path::new(&wt), &bin, &repo, mode)
            } else {
                hp::plan_hooks_mode(&a.name, Path::new(&wt), &bin, &repo, mode)
            };
            let ch = match res {
                Ok(c) => c,
                Err(e) => {
                    self.say("!", &format!("hooks {}: {e}", a.name));
                    continue;
                }
            };
            let shown = ch.path.display().to_string();
            match ch.kind {
                hp::ChangeKind::InvalidJson => {
                    self.say("!", &format!("hooks {}: settings.local.json is not valid JSON, left", a.name));
                    continue;
                }
                hp::ChangeKind::Added => self.say("+", &format!("hooks {} ({shown})", a.name)),
                hp::ChangeKind::Updated => self.say("~", &format!("hooks {} ({shown})", a.name)),
                hp::ChangeKind::Removed => self.say("-", &format!("hooks {} ({shown})", a.name)),
                hp::ChangeKind::Unchanged => {}
            }
            if self.apply {
                if ch.kind != hp::ChangeKind::Unchanged {
                    let what = if mode == Mode::Off { "removed" } else { "rendered" };
                    self.dlog("co-ceo", &format!("hooks {what} for {}", a.name), "declare.hooks");
                }
                if let Some(r) = st.agent_mut(&a.name).and_then(|r| r.as_object_mut()) {
                    match ch.sha {
                        Some(sha) if mode != Mode::Off => {
                            r.insert("hooks".into(), json!({"path": shown, "sha": sha}));
                        }
                        _ => {
                            r.shift_remove("hooks");
                        }
                    }
                }
            }
        }
    }

    // ---------- keys (8) ----------
    pub(super) fn keys_step(&mut self, st: &mut State) {
        let want = self.manifest.keys();
        if want.is_empty() && !st.has_section("keys") {
            return;
        }
        let cfg = ex::config_path();
        let refuse = |e: String| {
            let e = e.strip_prefix("! ").unwrap_or(&e).to_string();
            if e.starts_with("keys:") { e } else { format!("keys: {e}") }
        };
        let prev = match ex::preview_keys(self.manifest, &cfg) {
            Ok(o) => o,
            Err(e) => {
                self.say("!", &refuse(e.to_string()));
                return;
            }
        };
        let lines = match ex::plan_keys(self.manifest, &cfg) {
            Ok(l) => l,
            Err(e) => {
                self.say("!", &refuse(e.to_string()));
                return;
            }
        };
        let quiet = lines.is_empty();
        for l in lines {
            self.say(&l.mark.to_string(), &l.text);
        }
        if quiet && prev.changed {
            self.say("~", "keys block (re-rendered)");
        }
        if !self.apply {
            return;
        }
        if prev.changed {
            match ex::apply_keys(self.manifest, &cfg) {
                Ok(_) => {}
                Err(e) => {
                    self.say("!", &refuse(e.to_string()));
                    return;
                }
            }
            self.dlog("co-ceo", &format!("keys block written to {}", cfg.display()), "declare.keys");
            match self.client.reload_config() {
                Ok(r) if r.status == "applied" && r.diagnostics.is_empty() => {}
                Ok(r) => {
                    let text = if r.diagnostics.is_empty() { r.status.clone() } else { Value::Array(r.diagnostics.clone()).to_string() };
                    self.say("!", &format!("keys: herdr reload-config reported: {text}"));
                }
                Err(e) => self.say("!", &format!("keys: herdr reload-config reported: {e}")),
            }
        }
        if prev.bindings.is_empty() {
            st.0.shift_remove("keys");
        } else {
            let b: Map<String, Value> = prev.bindings.iter().map(|(a, k)| (a.clone(), json!(k))).collect();
            st.0.insert("keys".into(), json!({"config": cfg.to_string_lossy(), "bindings": b, "sha": prev.sha}));
        }
    }

    // ---------- jobs (2.4) ----------
    fn launchctl(&self, args: &[&str]) -> (i32, String) {
        let bin = std::env::var("HERDR_DECLARE_LAUNCHCTL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "launchctl".into());
        let mut argv = vec![bin];
        argv.extend(args.iter().map(|s| s.to_string()));
        run_proc(&argv, None, 30)
    }

    fn domain() -> String {
        // SAFETY: getuid has no preconditions.
        format!("gui/{}", unsafe { libc::getuid() })
    }

    fn load_plist(&mut self, id: &str, plist: &Path) {
        let (rc, out) = self.launchctl(&["bootstrap", &Self::domain(), &plist.to_string_lossy()]);
        if rc != 0 {
            self.say("!", &format!("job {id}: launchctl bootstrap failed ({})", out.trim()));
        }
    }

    fn unload_label(&mut self, label: &str) {
        // not loaded is fine: bootout then fails, and there is nothing to undo
        let _ = self.launchctl(&["bootout", &format!("{}/{label}", Self::domain())]);
    }

    pub(super) fn jobs_step(&mut self, st: &mut State) {
        let jobs = self.manifest.jobs();
        if jobs.is_empty() && !st.has_section("jobs") {
            return;
        }
        let dir = launch_agents_dir();
        let machine = hd_manifest::machine();
        let log_dir = gs(&self.cfg["globals"], "supervise_log")
            .and_then(|l| Path::new(l).parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from(&machine.home).join("Library/Logs/evergreen"));
        for j in &jobs {
            let had = st.section("jobs").get(&j.id).cloned();
            if j.bootstrap_only {
                // never touched; a record of ours from before it was flagged goes, the plist stays
                if had.is_some() {
                    self.say("!", &format!("job {}: bootstrap_only now, record dropped, plist left", j.id));
                    if self.apply {
                        st.section_mut("jobs").shift_remove(&j.id);
                    }
                }
                continue;
            }
            let every = j.interval.clone().unwrap_or_default();
            let new_rec = |label: Option<&str>, plist: Option<&Path>, origin: &str| {
                json!({"runner": j.runner, "label": label, "plist": plist.map(|p| p.to_string_lossy().into_owned()), "origin": origin})
            };
            if j.runner != "launchd" {
                // pane jobs are run by the runner; here they are only validated and recorded
                if let Some(c) = j.command.first().filter(|c| c.starts_with('/')) {
                    let c = hd_manifest::expand_tokens(c, &machine);
                    if !Path::new(&c).exists() {
                        self.say("!", &format!("job {}: command {c} not found", j.id));
                    }
                }
                if had.is_none() {
                    self.say("+", &format!("job {} ({}, every {every})", j.id, j.runner));
                    if self.apply {
                        st.section_mut("jobs").insert(j.id.clone(), new_rec(None, None, "created"));
                    }
                }
                continue;
            }
            let label = j.label.clone().unwrap_or_else(|| format!("com.evergreen.{}", j.id));
            let command: Vec<String> = j.command.iter().map(|c| hd_manifest::expand_tokens(c, &machine)).collect();
            let env: IndexMap<String, String> = j.env.iter().map(|(k, v)| (k.clone(), hd_manifest::expand_tokens(v, &machine))).collect();
            let text = render_plist(&PlistSpec {
                label: &label,
                command: &command,
                env: &env,
                every: j.interval.as_deref().and_then(interval_secs),
                out_log: log_dir.join(format!("{}.out.log", j.id)).to_string_lossy().into_owned(),
                err_log: log_dir.join(format!("{}.err.log", j.id)).to_string_lossy().into_owned(),
            });
            match had {
                None => {
                    if let Some(existing) = find_plist(&dir, &label) {
                        self.say("=", &format!("adopt job {} ({label})", j.id));
                        if self.apply {
                            st.section_mut("jobs").insert(j.id.clone(), new_rec(Some(&label), Some(&existing), "adopted"));
                        }
                        continue;
                    }
                    self.say("+", &format!("job {} (launchd, every {every})", j.id));
                    if self.apply {
                        let path = dir.join(format!("{label}.plist"));
                        match write_file(&path, &text) {
                            Err(e) => {
                                self.say("!", &format!("job {}: cannot write {} ({e})", j.id, path.display()));
                                continue;
                            }
                            Ok(()) => {
                                self.load_plist(&j.id, &path);
                                self.dlog("co-ceo", &format!("job {} rendered to {}", j.id, path.display()), "declare.job");
                                st.section_mut("jobs").insert(j.id.clone(), new_rec(Some(&label), Some(&path), "created"));
                            }
                        }
                    }
                }
                Some(rec) => {
                    // a plist we rendered follows the manifest; an adopted one is left as the user made it
                    let path = gs(&rec, "plist").map(PathBuf::from).unwrap_or_else(|| dir.join(format!("{label}.plist")));
                    let ours = gs(&rec, "origin") == Some("created");
                    let same = std::fs::read_to_string(&path).is_ok_and(|t| t == text);
                    if ours && !same {
                        self.say("~", &format!("job {} (launchd, every {every})", j.id));
                        if self.apply {
                            self.unload_label(&label);
                            match write_file(&path, &text) {
                                Err(e) => self.say("!", &format!("job {}: cannot write {} ({e})", j.id, path.display())),
                                Ok(()) => {
                                    self.load_plist(&j.id, &path);
                                    self.dlog("co-ceo", &format!("job {} re-rendered to {}", j.id, path.display()), "declare.job");
                                }
                            }
                        }
                    }
                }
            }
        }
        let declared: BTreeSet<String> = jobs.iter().map(|j| j.id.clone()).collect();
        let gone: Vec<String> = st.section("jobs").keys().filter(|k| !declared.contains(*k)).cloned().collect();
        for id in gone {
            let rec = st.section("jobs")[&id].clone();
            if gs(&rec, "runner") == Some("launchd") {
                self.say("-", &format!("job {id} (launchd, unloaded and removed)"));
                if self.apply {
                    if let Some(l) = gs(&rec, "label") {
                        self.unload_label(l);
                    }
                    // only a file inside the LaunchAgents dir is ours to delete
                    if let Some(p) = gs(&rec, "plist").map(PathBuf::from).filter(|p| p.starts_with(&dir)) {
                        let _ = std::fs::remove_file(p);
                    }
                    self.dlog("co-ceo", &format!("job {id} removed from manifest, unloaded and plist removed"), "declare.job");
                }
            } else {
                self.say("-", &format!("job {id} ({}, record dropped)", gs(&rec, "runner").unwrap_or("pane")));
            }
            if self.apply {
                st.section_mut("jobs").shift_remove(&id);
            }
        }
    }

    // ---------- plugin (8) ----------
    pub(super) fn plugin_step(&mut self, st: &mut State) {
        let Some(decl) = self.manifest.plugin() else { return };
        let id = decl.id.clone().unwrap_or_else(|| ex::PLUGIN_ID.to_string());
        let Some(repo) = ex::plugin_repo(decl.path.as_deref(), Path::new(&self.root)) else {
            self.say("!", &format!("plugin {id}: no plugin repo found (no herdr-plugin.toml beside this binary or at plugin.path), not linked"));
            return;
        };
        let herdr = ex::herdr_bin();
        let record = |st: &mut State, origin: &str| {
            st.0.insert("plugin".into(), json!({"id": id, "path": repo.to_string_lossy(), "origin": origin}));
        };
        let built = repo.join("target/release/herdr-declare").is_file();
        match ex::link_of(&herdr, &id) {
            Err(e) => self.say("!", &format!("plugin {id}: {e}")),
            Ok(ex::Link::At(p)) if ex::same_dir(&p, &repo) => {
                if st.0.get("plugin").is_none() {
                    self.say("=", &format!("adopt plugin {id} (link {})", repo.display()));
                    if self.apply {
                        record(st, "adopted");
                    }
                }
            }
            Ok(found) => {
                let relink = matches!(found, ex::Link::At(_));
                match &found {
                    ex::Link::At(p) => self.say("~", &format!("plugin {id} (relink {} -> {})", p.display(), repo.display())),
                    ex::Link::Missing => self.say("+", &format!("plugin {id} (link {})", repo.display())),
                }
                if self.apply {
                    if !built {
                        self.say("!", &format!("plugin {id}: {} is not built, run herdr-declare up", repo.display()));
                        return;
                    }
                    match ex::link(&herdr, &id, &repo, relink) {
                        Ok(()) => {
                            self.dlog("co-ceo", &format!("plugin {id} linked from {}", repo.display()), "declare.plugin");
                            record(st, "created");
                        }
                        Err(e) => self.say("!", &format!("plugin {id}: {e}")),
                    }
                }
            }
        }
    }
}
