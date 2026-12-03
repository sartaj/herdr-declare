//! The apply steps that follow `skills` and `subagents`: `hooks`, `keys`, `jobs`, `plugin` (contract 4, 7.7, 8) and `machines`.
//! Each is a no-op without its manifest key (and without a record of an earlier one). `plan` runs the same code
//! and only prints: every write sits behind `self.apply`.
use super::*;
use hd_extras as ex;
use hd_machine as hmc;
use hd_machine::Driver as _;
use hd_manifest::{Mode, VmDecl};
use std::time::Duration;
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

/// `Some((want, have))` when both are known and differ.
fn differs<T: PartialEq>(w: Option<T>, c: Option<T>) -> Option<(T, T)> {
    match (w, c) {
        (Some(w), Some(c)) if w != c => Some((w, c)),
        _ => None,
    }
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
            .unwrap_or_else(|| PathBuf::from(&machine.home).join("Library/Logs/herdr-declare"));
        let prefix = gs(&self.cfg["globals"], "label_prefix").unwrap_or("com.herdr-declare").to_string();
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
            let label = j.label.clone().unwrap_or_else(|| format!("{}.{}", prefix, j.id));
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

    // ---------- machines ----------
    fn machine_secrets_spec(m: &VmDecl) -> Option<hmc::secrets::SecretsSpec> {
        let sc = m.secrets.as_ref()?;
        Some(hmc::secrets::SecretsSpec {
            machine: m.name.clone(),
            prefix: sc.prefix.clone(),
            names: sc.names.clone(),
            env_vars: sc.env_vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            files: sc.files.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            // the Moshi pairing token comes from the phone: it may not be in gopass yet
            optional: m.moshi.iter().map(|x| x.pair_token.clone()).collect(),
        })
    }

    fn machine_moshi_spec(m: &VmDecl) -> Option<hmc::moshi::MoshiSpec> {
        let x = m.moshi.as_ref()?;
        let prefix = m.secrets.as_ref()?.prefix.clone();
        Some(hmc::moshi::MoshiSpec { machine: m.name.clone(), prefix, pair_token: x.pair_token.clone(), hooks: x.hooks.clone(), host_access: x.host_access, name: x.name.clone(), deliver: x.deliver.clone() })
    }

    fn machine_guest_spec(m: &VmDecl) -> Option<hmc::guest::GuestSpec> {
        let g = m.effective_guest()?;
        Some(hmc::guest::GuestSpec {
            machine: m.name.clone(),
            prefix: m.secrets.as_ref().map(|s| s.prefix.clone()),
            hostname: g.hostname.clone(),
            admin_password_rotate: g.admin_password_rotate,
            ssh_key_only: g.ssh_key_only,
            ssh_pubkey: g.ssh_pubkey.clone(),
            screensharing_off: g.screensharing_off,
            claude_preseed: g.claude_preseed,
            herdr_at_boot: g.herdr_at_boot,
            auto_login: g.auto_login,
            browser: g.browser.as_ref().map(|b| hmc::guest::BrowserSpec { app: b.app.clone(), profile: b.profile.clone(), cdp_port: b.cdp_port, logins: b.logins.clone() }),
            tcc: g.tcc.iter().map(|t| (t.client.clone(), t.services.clone(), t.target.clone())).collect(),
            dirs: m.dirs.keys().cloned().collect(),
            linux: m.is_linux(),
        })
    }

    fn machine_provision_spec(m: &VmDecl) -> hmc::provision::ProvisionSpec {
        hmc::provision::ProvisionSpec {
            brew: m.provision.brew.clone(),
            npm: m.provision.npm.clone(),
            run: m.provision.run.clone(),
            herdr: m.provision.herdr,
            casks: m.provision.casks.clone(),
            homebrew: m.provision.homebrew,
            secrets: m.secrets.is_some(),
            moshi: m.moshi.is_some(),
            linux: m.is_linux(),
            apt: m.provision.apt.clone(),
            claude: m.is_linux() && (m.provision.herdr || m.guest.as_ref().is_some_and(|g| g.claude_preseed)),
        }
    }

        /// Boot `m` detached, wait for its guest agent, then put its secrets in. Err is a one-line reason.
    fn machine_boot(&self, drv: &hmc::Tart, m: &VmDecl, running_others: usize) -> Result<(), String> {
        if !m.is_linux() && running_others >= hd_manifest::MAX_MACOS_VMS {
            return Err(format!("{running_others} macOS VMs are already running (the limit is {})", hd_manifest::MAX_MACOS_VMS));
        }
        let dirs: Vec<(String, PathBuf)> = m.dirs.iter().map(|(n, p)| (n.clone(), hmc::expand_home(p))).collect();
        for (_, p) in &dirs {
            // the shared folder lives on the Mac: made if missing, never deleted
            std::fs::create_dir_all(p).map_err(|e| format!("cannot create shared dir {}: {e}", p.display()))?;
        }
        drv.run_detached(&m.name, &hmc::RunOpts { dirs, vnc: m.display == "vnc", vnc_hypervisor: m.display == "vnc-hypervisor", network: m.network.clone() }).map_err(|e| e.to_string())?;
        drv.wait_ready(&m.name, Duration::from_secs(300)).map_err(|e| e.to_string())
    }

    /// `plan` lines for the `ui` sequences that `machine up` would run: `once` ones not yet recorded, `always` ones.
    fn say_ui_pending(&mut self, m: &VmDecl, rec: Option<&Value>, running: bool) {
        for s in &m.ui {
            let pending = match s.run {
                hmc::ui::RunMode::Once => rec.and_then(|r| r.get("ui")).and_then(|u| u.get(&s.name)).is_none(),
                hmc::ui::RunMode::Always => true,
                hmc::ui::RunMode::Manual => false,
            };
            if pending && running {
                self.say("~", &format!("machine {} ui: {} ({}, runs on machine up)", m.name, s.name, s.run.as_str()));
            }
        }
    }

    fn machine_record(m: &VmDecl, provisioned: Vec<String>, origin: &str, now: i64) -> Value {
        let dirs: Map<String, Value> = m.dirs.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        json!({"driver": m.driver, "image": m.image, "cpu": m.cpu, "memory_mb": m.memory_mb, "disk_gb": m.disk_gb,
            "display": m.display, "network": m.network, "dirs": dirs, "provisioned": provisioned, "origin": origin, "created_at": iso(now)})
    }

    fn save_now(&mut self, st: &mut State) {
        if let Err(e) = save_state(&self.state_path, st, self.sup.now) {
            self.say("!", &format!("machines: cannot write {}: {e}", self.state_path.display()));
        }
    }

    pub(super) fn machines_step(&mut self, st: &mut State) {
        let want = self.manifest.machines();
        for a in self.manifest.agents().iter().filter(|a| a.machine.is_some()) {
            let line = format!("agent {} (runs in machine {}, reconciled by that VM's herdr)", a.name, a.machine.as_deref().unwrap_or(""));
            self.say("=", &line);
        }
        if want.is_empty() && !st.has_section("machines") {
            return;
        }
        let state_dir = self.state_path.parent().map(Path::to_path_buf).unwrap_or_default();
        let drv = hmc::Tart::new(&state_dir);
        let vms = match drv.list() {
            Ok(v) => v,
            Err(e) => {
                self.say("!", &format!("machines: tart is not usable ({e}), machines skipped"));
                return;
            }
        };
        // Apple's cap is on macOS guests: declared Linux machines are not counted
        let linux_names: Vec<String> = want.iter().filter(|m| m.is_linux()).map(|m| m.name.clone()).collect();
        let running_now = |vms: &[hmc::VmInfo], except: &str| vms.iter().filter(|v| v.running && v.name != except && !linux_names.contains(&v.name)).count();
        for m in &want {
            let info = vms.iter().find(|v| v.name == m.name);
            let rec = st.section("machines").get(&m.name).cloned();
            let pspec = Self::machine_provision_spec(m);
            let steps = hmc::provision::steps(&pspec);
            let secrets = Self::machine_secrets_spec(m);
            if info.is_none() {
                // new (a record of a VM that is gone starts over)
                self.say("+", &format!("machine {} (tart, from {})", m.name, m.image));
                if !self.apply {
                    continue;
                }
                let res = (|| -> Result<Vec<String>, String> {
                    drv.clone_vm(&m.image, &m.name).map_err(|e| format!("clone: {e}"))?;
                    drv.set(&m.name, &hmc::Resources { cpu: m.cpu, memory_mb: m.memory_mb, disk_gb: m.disk_gb })
                        .map_err(|e| format!("set: {e}"))?;
                    Ok(Vec::new())
                })();
                match res {
                    Err(e) => {
                        self.say("!", &format!("machine {}: {e}", m.name));
                        continue;
                    }
                    Ok(done) => {
                        st.section_mut("machines").insert(m.name.clone(), Self::machine_record(m, done, "created", self.sup.now));
                        self.save_now(st);
                    }
                }
                self.dlog("co-ceo", &format!("machine {} cloned from {}", m.name, m.image), "declare.machine");
                self.machine_up_and_provision(st, &drv, m, &steps, &pspec, secrets.as_ref(), running_now(&vms, &m.name));
                continue;
            }
            let info = info.expect("checked");
            let Some(rec) = rec else {
                self.say("=", &format!("adopt machine {} (a tart VM of that name exists)", m.name));
                self.say_ui_pending(m, None, info.running);
                if self.apply {
                    // an adopted VM was set up by hand: its provision is taken as done
                    let done: Vec<String> = steps.iter().map(|s| s.id.clone()).collect();
                    st.section_mut("machines").insert(m.name.clone(), Self::machine_record(m, done, "adopted", self.sup.now));
                }
                continue;
            };
            // drift
            let mut diffs: Vec<String> = Vec::new();
            let mut notes: Vec<String> = Vec::new();
            let cur = drv.config(&m.name).unwrap_or_default();
            let mut res = hmc::Resources::default();
            if let Some((w, c)) = differs(m.cpu, cur.cpu) {
                diffs.push(format!("cpu {c} -> {w}"));
                res.cpu = Some(w);
            }
            if let Some((w, c)) = differs(m.memory_mb, cur.memory_mb) {
                diffs.push(format!("memory {c}M -> {w}M"));
                res.memory_mb = Some(w);
            }
            if let Some((w, c)) = differs(m.disk_gb, cur.disk_gb) {
                if w < c {
                    notes.push(format!("machine {}: disk {c}G -> {w}G is a shrink, tart only grows disks (reset to apply)", m.name));
                } else {
                    diffs.push(format!("disk {c}G -> {w}G"));
                    res.disk_gb = Some(w);
                }
            }
            let rec_dirs: BTreeMap<String, String> =
                rec.get("dirs").and_then(Value::as_object).map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect()).unwrap_or_default();
            let want_dirs: BTreeMap<String, String> = m.dirs.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let mut restart = false;
            if rec_dirs != want_dirs {
                diffs.push(format!("dirs {} -> {}", rec_dirs.keys().cloned().collect::<Vec<_>>().join(","), want_dirs.keys().cloned().collect::<Vec<_>>().join(",")));
                restart = true;
            }
            if gs(&rec, "network").unwrap_or("nat") != m.network {
                diffs.push(format!("network {} -> {}", gs(&rec, "network").unwrap_or("nat"), m.network));
                restart = true;
            }
            if gs(&rec, "display").is_some_and(|d| d != m.display) {
                diffs.push(format!("display {} -> {}", gs(&rec, "display").unwrap_or(""), m.display));
                restart = true;
            }
            if gs(&rec, "image").is_some_and(|i| i != m.image) {
                notes.push(format!("machine {}: image is now {} but the VM was cloned from {} (machine reset to re-clone)", m.name, m.image, gs(&rec, "image").unwrap_or("")));
            }
            let hardware = res.cpu.is_some() || res.memory_mb.is_some() || res.disk_gb.is_some();
            let done: Vec<String> = rec.get("provisioned").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
            let pending: Vec<&hmc::provision::Step> = steps.iter().filter(|s| !done.contains(&s.id)).collect();
            if !diffs.is_empty() {
                self.say("~", &format!("machine {} ({})", m.name, diffs.join(", ")));
            }
            for n in notes {
                self.say("!", &n);
            }
            if !info.running {
                self.say("~", &format!("machine {} (stopped, boot)", m.name));
            }
            for s in &pending {
                self.say("~", &format!("machine {} provision: {}", m.name, s.label));
            }
            // a failed first sync is retried; later syncs happen on boot
            let need_secrets = secrets.is_some() && rec.get("secrets").is_none();
            if need_secrets && info.running {
                self.say("~", &format!("machine {} secrets (not synced yet)", m.name));
            }
            let guest_pending = Self::machine_guest_spec(m).map(|g| g.pending(Some(&rec))).unwrap_or_default();
            if info.running {
                for (_, _, label) in &guest_pending {
                    self.say("~", &format!("machine {} guest: {label}", m.name));
                }
            }
            let need_moshi = Self::machine_moshi_spec(m).is_some_and(|ms| !ms.is_done(Some(&rec)));
            if need_moshi && info.running {
                self.say("~", &format!("machine {} moshi (pair, hooks, service)", m.name));
            }
            self.say_ui_pending(m, Some(&rec), info.running);
            if !self.apply {
                continue;
            }
            if (hardware || restart) && info.running {
                if let Err(e) = drv.stop(&m.name) {
                    self.say("!", &format!("machine {}: stop failed ({e}), drift left", m.name));
                    continue;
                }
            }
            if hardware {
                if let Err(e) = drv.set(&m.name, &res) {
                    self.say("!", &format!("machine {}: set failed ({e})", m.name));
                }
            }
            let rec_mut = st.section_mut("machines").entry(m.name.clone()).or_insert_with(|| json!({}));
            if let Some(o) = rec_mut.as_object_mut() {
                let dirs: Map<String, Value> = m.dirs.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                o.insert("cpu".into(), json!(m.cpu));
                o.insert("memory_mb".into(), json!(m.memory_mb));
                o.insert("disk_gb".into(), json!(m.disk_gb));
                o.insert("dirs".into(), json!(dirs));
                o.insert("display".into(), json!(m.display));
                o.insert("network".into(), json!(m.network));
            }
            let was_running = info.running && !(hardware || restart);
            if was_running {
                if !pending.is_empty() || need_secrets || need_moshi || !guest_pending.is_empty() {
                    self.machine_finish(st, &drv, m, &steps, &pspec, secrets.as_ref());
                }
            } else {
                self.machine_up_and_provision(st, &drv, m, &steps, &pspec, secrets.as_ref(), running_now(&vms, &m.name));
            }
            self.save_now(st);
        }
        // removed: our records without a declaration
        let declared: BTreeSet<String> = want.iter().map(|m| m.name.clone()).collect();
        let gone: Vec<String> = st.section("machines").keys().filter(|k| !declared.contains(*k)).cloned().collect();
        for n in gone {
            let final_name = format!("{n}-final");
            self.say("-", &format!("machine {n} (stop, snapshot to {final_name}, delete; the shared dirs on the Mac stay)"));
            if !self.apply {
                continue;
            }
            if !self.yes {
                self.say("!", &format!("machine {n}: removal needs --yes, nothing done"));
                continue;
            }
            let exists = vms.iter().any(|v| v.name == n);
            if exists {
                let step = (|| -> Result<(), String> {
                    if vms.iter().any(|v| v.name == n && v.running) {
                        drv.stop(&n).map_err(|e| format!("stop: {e}"))?;
                    }
                    if vms.iter().any(|v| v.name == final_name) {
                        drv.delete(&final_name).map_err(|e| format!("replace old snapshot: {e}"))?;
                    }
                    drv.clone_vm(&n, &final_name).map_err(|e| format!("snapshot: {e}"))?;
                    drv.delete(&n).map_err(|e| format!("delete: {e}"))
                })();
                if let Err(e) = step {
                    self.say("!", &format!("machine {n}: {e}, record kept"));
                    continue;
                }
            }
            st.section_mut("machines").shift_remove(&n);
            self.dlog("co-ceo", &format!("machine {n} removed from manifest, snapshot {final_name}, VM deleted"), "declare.machine");
            self.save_now(st);
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// Boot, provision what is pending, sync secrets. Reasons for a stop are printed, never fatal.
    fn machine_up_and_provision(
        &mut self,
        st: &mut State,
        drv: &hmc::Tart,
        m: &VmDecl,
        steps: &[hmc::provision::Step],
        pspec: &hmc::provision::ProvisionSpec,
        secrets: Option<&hmc::secrets::SecretsSpec>,
        running_others: usize,
    ) {
        if let Err(e) = self.machine_boot(drv, m, running_others) {
            self.say("!", &format!("machine {}: boot failed: {e}", m.name));
            return;
        }
        self.dlog("co-ceo", &format!("machine {} booted", m.name), "declare.machine");
        self.machine_finish(st, drv, m, steps, pspec, secrets);
    }

    /// Provision what is pending, then sync secrets. The VM is up.
    fn machine_finish(
        &mut self,
        st: &mut State,
        drv: &hmc::Tart,
        m: &VmDecl,
        steps: &[hmc::provision::Step],
        pspec: &hmc::provision::ProvisionSpec,
        secrets: Option<&hmc::secrets::SecretsSpec>,
    ) {
        if !self.machine_provision(st, drv, m, steps, pspec) {
            return;
        }
        if let Some(s) = secrets {
            match hmc::secrets::sync(drv, &m.name, s) {
                Ok(r) => {
                    // names and the guest's public key only; never a value
                    if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                        o.insert("secrets".into(), json!({"prefix": s.prefix, "recipient": r.recipient, "names": r.names, "synced_at": iso(self.sup.now)}));
                    }
                    self.dlog("co-ceo", &format!("machine {} secrets synced ({} names)", m.name, r.names.len()), "declare.machine");
                    if !r.absent.is_empty() {
                        self.say("!", &format!("machine {}: not in the Mac's gopass yet: {}", m.name, r.absent.join(", ")));
                    }
                }
                Err(e) => {
                    self.say("!", &format!("machine {}: secrets: {e}", m.name));
                    return;
                }
            }
        }
        // guest settings first (the hostname is what the moshi host link advertises), moshi last
        if !self.machine_guest(st, drv, m) {
            return;
        }
        self.machine_moshi(st, drv, m);
    }

    /// The `guest:` stages not yet recorded, in order (ssh key-only before the password rotation). Each is
    /// recorded as it finishes. False when one failed: the rest wait for the next apply.
    fn machine_guest(&mut self, st: &mut State, drv: &hmc::Tart, m: &VmDecl) -> bool {
        let Some(gs) = Self::machine_guest_spec(m) else { return true };
        let pending = gs.pending(st.section("machines").get(&m.name));
        for (stage, value, label) in pending {
            match hmc::guest::run_stage(drv, &m.name, &gs, stage) {
                Ok(lines) => {
                    let skipped = hmc::guest::was_skipped(&lines);
                    for l in &lines {
                        self.say(if skipped { "!" } else { "=" }, &format!("machine {} guest {}: {l}", m.name, stage.id()));
                    }
                    if skipped {
                        continue;
                    }
                    if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                        if let Some(g) = o.entry("guest").or_insert_with(|| json!({})).as_object_mut() {
                            g.insert(stage.id().into(), hmc::guest::record(&value, &iso(self.sup.now)));
                        }
                    }
                    self.save_now(st);
                    self.dlog("co-ceo", &format!("machine {} guest: {label}", m.name), "declare.machine");
                }
                Err(e) => {
                    self.say("!", &format!("machine {}: guest {}: {e}; rerun apply to resume", m.name, stage.id()));
                    return false;
                }
            }
        }
        true
    }

    /// The `moshi:` stage, once the secrets are in the guest. Recorded in state.json when it completes; a missing
    /// pairing token skips it (retried on the next apply), a failure is reported and retried too.
    fn machine_moshi(&mut self, st: &mut State, drv: &hmc::Tart, m: &VmDecl) {
        let Some(ms) = Self::machine_moshi_spec(m) else { return };
        if ms.is_done(st.section("machines").get(&m.name)) {
            return;
        }
        match hmc::moshi::stage(drv, &m.name, &ms) {
            Ok(hmc::moshi::Outcome::Skipped(why)) => self.say("!", &format!("machine {}: moshi skipped, {why}", m.name)),
            Ok(hmc::moshi::Outcome::Pending(lines, why)) => {
                for l in &lines {
                    self.say("=", &format!("machine {} moshi: {l}", m.name));
                }
                self.say("!", &format!("machine {}: moshi pending, {why}", m.name));
            }
            Ok(hmc::moshi::Outcome::Done(lines)) => {
                for l in &lines {
                    self.say("=", &format!("machine {} moshi: {l}", m.name));
                }
                if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                    o.insert("moshi".into(), ms.record(&iso(self.sup.now)));
                }
                self.save_now(st);
                self.dlog("co-ceo", &format!("machine {} moshi set up", m.name), "declare.machine");
            }
            Err(e) => self.say("!", &format!("machine {}: moshi: {e}", m.name)),
        }
    }

    /// Run the steps not yet recorded; each is recorded as it finishes. False when one failed.
    fn machine_provision(
        &mut self,
        st: &mut State,
        drv: &hmc::Tart,
        m: &VmDecl,
        steps: &[hmc::provision::Step],
        pspec: &hmc::provision::ProvisionSpec,
    ) -> bool {
        let done: Vec<String> = st
            .section("machines")
            .get(&m.name)
            .and_then(|r| r.get("provisioned"))
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
            .unwrap_or_default();
        for s in steps.iter().filter(|s| !done.contains(&s.id)) {
            if let Err(e) = hmc::provision::run_step(drv, &m.name, s, pspec) {
                self.say("!", &format!("machine {}: provision step failed ({e}); rerun apply to resume", m.name));
                return false;
            }
            if let Some(a) = st.section_mut("machines").get_mut(&m.name).and_then(|r| r.get_mut("provisioned")).and_then(Value::as_array_mut) {
                a.push(json!(s.id));
            }
            self.save_now(st);
            self.dlog("co-ceo", &format!("machine {} provisioned: {}", m.name, s.id), "declare.machine");
        }
        true
    }
}
