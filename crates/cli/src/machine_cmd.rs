//! `herdr-declare machine ...`: the declared VMs from the command line. The contract the MCP server relies on:
//! `exec` forwards stdin and returns the guest's exit code, `screenshot` writes PNG bytes to stdout, the rest
//! print status text and exit 0 or non-zero.
use clap::Subcommand;
use hd_machine as hmc;
use hd_machine::Driver;
use hd_manifest as hm;
use hd_plan as hp;
use serde_json::{json, Value};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

#[derive(Subcommand)]
pub enum MachineKind {
    /// List declared machines and their state
    Ls { name: Option<String> },
    /// Create (if missing), boot, provision and inject secrets
    Up { name: String },
    /// Stop the VM (it keeps its disk)
    Down { name: String },
    /// Delete the VM and clone it again from the image (the shared dirs on the Mac stay)
    Reset { name: String },
    /// Run a command in the guest: stdin goes through, the guest's exit code comes back
    Exec {
        name: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        argv: Vec<String>,
    },
    /// An interactive shell in the guest
    Ssh { name: String },
    /// Run one declared UI sequence (steps driven over the hypervisor VNC with OCR)
    Ui {
        name: String,
        sequence: String,
        /// Run even when the sequence's check passes
        #[arg(long)]
        force: bool,
    },
    /// Answer a pending `ask` step (for example a 2FA code): writes the value where the waiting sequence reads it
    Answer {
        name: String,
        var: String,
        /// The value; read from stdin (hidden on a terminal) when omitted
        value: Option<String>,
    },
    /// The fixed address to view the machine's display from a VNC app (needs `vnc_port`, or a running VM)
    Vnc {
        name: String,
        /// Print the VNC password too (it changes on every boot)
        #[arg(long)]
        show_password: bool,
    },
    /// Forward the machine's fixed `vnc_port` to its live VNC port (run by the LaunchAgent `machine up` installs)
    VncProxy { name: String },
    /// PNG of the guest screen (the VNC display when the machine has one): bytes on stdout, or -o FILE
    Screenshot {
        name: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// The machine's gopass sub-store
    Secrets {
        #[command(subcommand)]
        kind: SecretsKind,
    },
}

#[derive(Subcommand)]
pub enum SecretsKind {
    /// Write the sub-store as one age-encrypted tar (default ./<name>.secrets.tar)
    Export {
        name: String,
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Put the sub-store into the guest's gopass and render its env file and files (a fresh export unless --file)
    Import {
        name: String,
        #[arg(long)]
        file: Option<PathBuf>,
    },
}

fn set_path() {
    let home = std::env::var("HOME").unwrap_or_default();
    let extra = [format!("{home}/homebrew/bin"), "/opt/homebrew/bin".into(), format!("{home}/.local/bin"), "/usr/bin".into(), "/bin".into(), "/usr/local/bin".into()].join(":");
    // appended: a stub earlier on PATH still wins
    let path = format!("{}:{extra}", std::env::var("PATH").unwrap_or_default());
    // SAFETY: called first thing, before any thread exists.
    unsafe { std::env::set_var("PATH", path) };
}

fn fail(msg: &str) -> ExitCode {
    eprintln!("machine: {msg}");
    ExitCode::from(1)
}

struct Ctx {
    decl: hm::VmDecl,
    drv: hmc::Tart,
    state_path: PathBuf,
}

fn state_path() -> PathBuf {
    std::env::var("ORCH_DECLARE_STATE").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| hm::repo_root().join(hm::DECLARED_DIR).join("state.json"))
}

fn load_decls() -> Result<Vec<hm::VmDecl>, String> {
    let m = hm::read_manifest(&hm::config_path(None)).map_err(|e| format!("invalid manifest:\n{e}"))?;
    Ok(m.machines())
}

fn ctx(name: &str) -> Result<Ctx, String> {
    let decl = load_decls()?.into_iter().find(|m| m.name == name).ok_or_else(|| format!("no machine {name} declared in the manifest"))?;
    let state_path = state_path();
    let dir = state_path.parent().map(Path::to_path_buf).unwrap_or_default();
    let drv = hmc::Tart::new(&dir).with_ssh_user(decl.ssh_user.clone()).with_linux(decl.is_linux());
    Ok(Ctx { drv, decl, state_path })
}

fn secrets_spec(m: &hm::VmDecl) -> Option<hmc::secrets::SecretsSpec> {
    let s = m.secrets.as_ref()?;
    Some(hmc::secrets::SecretsSpec {
        machine: m.name.clone(),
        prefix: s.prefix.clone(),
        names: s.names.clone(),
        env_vars: s.env_vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        files: s.files.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        // the Moshi pairing token comes from the phone: it may not be in gopass yet
        optional: m.moshi.iter().map(|x| x.pair_token.clone()).collect(),
    })
}

fn moshi_spec(m: &hm::VmDecl) -> Option<hmc::moshi::MoshiSpec> {
    let x = m.moshi.as_ref()?;
    let prefix = m.secrets.as_ref()?.prefix.clone();
    Some(hmc::moshi::MoshiSpec { machine: m.name.clone(), prefix, pair_token: x.pair_token.clone(), hooks: x.hooks.clone(), host_access: x.host_access, name: x.name.clone(), deliver: x.deliver.clone() })
}

fn guest_spec(m: &hm::VmDecl) -> Option<hmc::guest::GuestSpec> {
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

fn pspec(m: &hm::VmDecl) -> hmc::provision::ProvisionSpec {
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
        // Claude Code comes with the herdr stack, or when the guest is pre-seeded for it
        claude: m.is_linux() && (m.provision.herdr || m.guest.as_ref().is_some_and(|g| g.claude_preseed)),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn iso(ts: i64) -> String {
    chrono_free_iso(ts)
}

/// UTC `YYYY-MM-DDTHH:MM:SSZ` without a date crate (the state record only needs a sortable stamp).
fn chrono_free_iso(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    let (mut y, mut d) = (1970i64, days);
    loop {
        let len = if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 366 } else { 365 };
        if d < len {
            break;
        }
        d -= len;
        y += 1;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let ml = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut mo = 0;
    while d >= ml[mo] {
        d -= ml[mo];
        mo += 1;
    }
    format!("{y:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", mo + 1, d + 1, secs / 3600, secs % 3600 / 60, secs % 60)
}

fn with_state<T>(c: &Ctx, f: impl FnOnce(&mut hp::State) -> T) -> Result<T, String> {
    let _lock = match hp::lock_apply(&c.state_path) {
        Ok(Some(l)) => l,
        Ok(None) => return Err("another apply or machine command is running".into()),
        Err(e) => return Err(format!("cannot take the state lock: {e}")),
    };
    let mut st = hp::load_state(&c.state_path).map_err(|e| e.to_string())?.unwrap_or_else(|| hp::new_state(now()));
    let r = f(&mut st);
    hp::save_state(&c.state_path, &mut st, now()).map_err(|e| format!("cannot write {}: {e}", c.state_path.display()))?;
    Ok(r)
}

/// Boot detached and, when `wait`, until the guest answers `exec`. A VM already running is left alone.
fn boot(c: &Ctx, wait: bool) -> Result<(), String> {
    let list = c.drv.list().map_err(|e| e.to_string())?;
    if list.iter().any(|v| v.name == c.decl.name && v.running) {
        return Ok(());
    }
    // Apple's cap is on macOS guests: a Linux machine is not limited, and declared Linux machines are not counted
    let linux_names: Vec<String> = load_decls()?.into_iter().filter(|d| d.is_linux()).map(|d| d.name).collect();
    let others = list.iter().filter(|v| v.running && v.name != c.decl.name && !linux_names.contains(&v.name)).count();
    if !c.decl.is_linux() && others >= hm::MAX_MACOS_VMS {
        return Err(format!("{others} macOS VMs are already running (the limit is {})", hm::MAX_MACOS_VMS));
    }
    let dirs: Vec<(String, PathBuf)> = c.decl.dirs.iter().map(|(n, p)| (n.clone(), hmc::expand_home(p))).collect();
    for (_, p) in &dirs {
        std::fs::create_dir_all(p).map_err(|e| format!("cannot create shared dir {}: {e}", p.display()))?;
    }
    c.drv.run_detached(&c.decl.name, &hmc::RunOpts { dirs, vnc: c.decl.display == "vnc", vnc_hypervisor: c.decl.display == "vnc-hypervisor", network: c.decl.network.clone() }).map_err(|e| e.to_string())?;
    if c.decl.display == "vnc-hypervisor" {
        hand_off_vnc_password(c);
    }
    if wait { wait_exec(c) } else { Ok(()) }
}

/// After a boot wrote vnc.json: with gopass secrets, keep the new password at `<prefix>/vnc-password` (stdin, never argv).
fn hand_off_vnc_password(c: &Ctx) {
    let Some(s) = c.decl.secrets.as_ref().filter(|s| s.provider == "gopass") else { return };
    let Ok(info) = c.drv.vnc_info(&c.decl.name) else { return };
    let path = format!("{}/vnc-password", s.prefix);
    match hmc::secrets::put_secret(&path, &info.password) {
        Ok(()) => println!("{}: VNC password stored in gopass at {path}", c.decl.name),
        Err(e) => eprintln!("{}: could not store the VNC password in gopass at {path}: {e}", c.decl.name),
    }
}

/// With `vnc_port` set, keep a per-machine LaunchAgent running `machine vnc-proxy` (left in place by `machine down`).
fn ensure_vnc_proxy(c: &Ctx) -> Result<(), String> {
    let Some(port) = c.decl.vnc_port else { return Ok(()) };
    let exe = std::env::current_exe().map_err(|e| format!("cannot find own path: {e}"))?;
    let argv: Vec<String> = [exe.to_string_lossy().into_owned(), "--root".into(), hm::repo_root().to_string_lossy().into_owned(), "machine".into(), "vnc-proxy".into(), c.decl.name.clone()].to_vec();
    let env: Vec<(String, String)> = std::env::var("ORCH_DECLARE_STATE").ok().filter(|v| !v.is_empty()).map(|v| ("ORCH_DECLARE_STATE".to_string(), v)).into_iter().collect();
    let log = c.drv.vm_dir(&c.decl.name).join("vnc-proxy.log");
    let what = hmc::vnc_endpoint::install_agent(&c.decl.name, &argv, &env, &log).map_err(|e| e.to_string())?;
    println!("{}: VNC proxy on port {port} ({what}, {})", c.decl.name, hmc::vnc_endpoint::label(&c.decl.name));
    Ok(())
}

fn vnc_cmd(c: &Ctx, show_password: bool) -> Result<(), String> {
    let name = &c.decl.name;
    if c.decl.display != "vnc-hypervisor" {
        return Err(format!("machine {name} has no hypervisor VNC display: declare display: vnc-hypervisor"));
    }
    let live = c.drv.vnc_info(name).ok();
    let port = c.decl.vnc_port.or(live.as_ref().map(|i| i.port)).ok_or_else(|| format!("{name} has no live VNC port yet: machine up {name}"))?;
    let host = hmc::vnc_endpoint::lan_host().ok_or("cannot work out this Mac's LAN name or address")?;
    println!("vnc://{host}:{port}");
    if c.decl.vnc_port.is_some() && live.is_none() {
        println!("(the VM has no live display right now: connections fail until machine up {name})");
    }
    match c.decl.secrets.as_ref().filter(|s| s.provider == "gopass") {
        Some(s) => println!("password: gopass show {}/vnc-password (it changes on every boot)", s.prefix),
        None => println!("password: {} (field password, mode 0600; it changes on every boot)", c.drv.vnc_file(name).display()),
    }
    if show_password {
        let i = live.ok_or_else(|| format!("{name} has no live VNC display, so no password"))?;
        println!("{}", i.password);
    }
    Ok(())
}

fn wait_exec(c: &Ctx) -> Result<(), String> {
    c.drv.wait_ready(&c.decl.name, Duration::from_secs(300)).map_err(|e| e.to_string())
}

/// The `before_exec` sequences that are due (they run with no guest exec, so `check` is not consulted: a
/// recorded `once` is the only memory they have).
fn bootstrap_due(c: &Ctx) -> Result<Vec<&hmc::ui::Sequence>, String> {
    let mut v = Vec::new();
    for s in c.decl.ui.iter().filter(|s| s.before_exec) {
        let due = match s.run {
            hmc::ui::RunMode::Always => true,
            hmc::ui::RunMode::Once => !ui_done(c, &s.name)?,
            hmc::ui::RunMode::Manual => false,
        };
        if due {
            v.push(s);
        }
    }
    Ok(v)
}

fn create(c: &Ctx) -> Result<(), String> {
    let m = &c.decl;
    c.drv.clone_vm(&m.image, &m.name).map_err(|e| format!("clone: {e}"))?;
    c.drv.set(&m.name, &hmc::Resources { cpu: m.cpu, memory_mb: m.memory_mb, disk_gb: m.disk_gb }).map_err(|e| format!("set: {e}"))?;
    let dirs: serde_json::Map<String, Value> = m.dirs.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let rec = json!({"driver": m.driver, "image": m.image, "cpu": m.cpu, "memory_mb": m.memory_mb, "disk_gb": m.disk_gb,
        "display": m.display, "network": m.network, "dirs": dirs, "provisioned": [], "origin": "created", "created_at": iso(now())});
    with_state(c, |st| {
        st.section_mut("machines").insert(m.name.clone(), rec);
    })
}

fn provision_and_secrets(c: &Ctx) -> Result<(), String> {
    let m = &c.decl;
    let spec = pspec(m);
    let done: Vec<String> = with_state(c, |st| {
        st.section("machines").get(&m.name).and_then(|r| r.get("provisioned")).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
    })?;
    for s in hmc::provision::steps(&spec).iter().filter(|s| !done.contains(&s.id)) {
        println!("provision {}: {}", m.name, s.label);
        hmc::provision::run_step(&c.drv, &m.name, s, &spec).map_err(|e| format!("provision step failed ({e}); rerun up to resume"))?;
        let id = s.id.clone();
        with_state(c, |st| {
            let rec = st.section_mut("machines").entry(m.name.clone()).or_insert_with(|| json!({"provisioned": []}));
            if let Some(a) = rec.get_mut("provisioned").and_then(Value::as_array_mut) {
                a.push(json!(id));
            }
        })?;
    }
    if let Some(s) = secrets_spec(m) {
        let r = hmc::secrets::sync(&c.drv, &m.name, &s).map_err(|e| format!("secrets: {e}"))?;
        println!("secrets {}: {} names synced (guest key {})", m.name, r.names.len(), r.recipient);
        if !r.absent.is_empty() {
            println!("secrets {}: not in the Mac's gopass yet: {}", m.name, r.absent.join(", "));
        }
        with_state(c, |st| {
            if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                o.insert("secrets".into(), json!({"prefix": s.prefix, "recipient": r.recipient, "names": r.names, "synced_at": iso(now())}));
            }
        })?;
    }
    if let Some(gs) = guest_spec(m) {
        let rec = with_state(c, |st| st.section("machines").get(&m.name).cloned())?;
        for (stage, value, label) in gs.stages() {
            // the Claude pre-seed is cheap and picks up repos cloned since: it runs on every up
            let always = stage == hmc::guest::Stage::ClaudePreseed;
            if !always && hmc::guest::stage_done(rec.as_ref(), stage, &value) {
                continue;
            }
            println!("guest {}: {label}", m.name);
            let lines = hmc::guest::run_stage(&c.drv, &m.name, &gs, stage).map_err(|e| format!("guest {}: {e}", stage.id()))?;
            let skipped = hmc::guest::was_skipped(&lines);
            for l in lines {
                println!("guest {}: {l}", m.name);
            }
            if skipped {
                continue;
            }
            with_state(c, |st| {
                if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                    let g = o.entry("guest").or_insert_with(|| json!({}));
                    if let Some(go) = g.as_object_mut() {
                        go.insert(stage.id().into(), hmc::guest::record(&value, &iso(now())));
                    }
                }
            })?;
        }
    }
    if let Some(ms) = moshi_spec(m) {
        let rec = with_state(c, |st| st.section("machines").get(&m.name).cloned())?;
        if ms.is_done(rec.as_ref()) {
            println!("moshi {}: already set up", m.name);
        } else {
            match hmc::moshi::stage(&c.drv, &m.name, &ms).map_err(|e| format!("moshi: {e}"))? {
                hmc::moshi::Outcome::Skipped(why) => println!("moshi {}: skipped, {why}", m.name),
                hmc::moshi::Outcome::Pending(lines, why) => {
                    for l in lines {
                        println!("moshi {}: {l}", m.name);
                    }
                    println!("moshi {}: pending, {why}", m.name);
                }
                hmc::moshi::Outcome::Done(lines) => {
                    for l in lines {
                        println!("moshi {}: {l}", m.name);
                    }
                    with_state(c, |st| {
                        if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                            o.insert("moshi".into(), ms.record(&iso(now())));
                        }
                    })?;
                }
            }
        }
    }
    Ok(())
}

fn ui_done(c: &Ctx, seq: &str) -> Result<bool, String> {
    with_state(c, |st| st.section("machines").get(&c.decl.name).and_then(|r| r.get("ui")).and_then(|u| u.get(seq)).is_some())
}

/// Run one sequence: skip when its check passes (unless `force`), stop at the first failing step, record success.
fn run_ui_seq(c: &Ctx, seq: &hmc::ui::Sequence, force: bool) -> Result<(), String> {
    let env = hmc::ui::UiEnv { tart: &c.drv, vm: &c.decl.name, secrets_prefix: c.decl.secrets.as_ref().map(|s| s.prefix.as_str()), moshi: c.decl.moshi.is_some() };
    let record = |how: &str| {
        with_state(c, |st| {
            if let Some(o) = st.section_mut("machines").entry(c.decl.name.clone()).or_insert_with(|| json!({"provisioned": []})).as_object_mut() {
                let u = o.entry("ui").or_insert_with(|| json!({}));
                if let Some(uo) = u.as_object_mut() {
                    uo.insert(seq.name.clone(), json!({"how": how, "done_at": iso(now())}));
                }
            }
        })
    };
    if !force && !seq.before_exec && seq.check.is_some() && hmc::ui::check_passes(&env, seq).map_err(|e| format!("ui {}: check: {e}", seq.name))? {
        println!("ui {}/{}: check passes, nothing to do", c.decl.name, seq.name);
        return record("check");
    }
    let mut say = |l: &str| println!("ui {}/{}: {l}", c.decl.name, seq.name);
    hmc::ui::run(&env, seq, &mut say).map_err(|e| e.to_string())?;
    record("ran")
}

/// The `run: once` sequences not yet recorded and the `run: always` ones, after the guest stages.
fn run_pending_ui(c: &Ctx) -> Result<(), String> {
    for seq in c.decl.ui.iter().filter(|s| !s.before_exec) {
        let due = match seq.run {
            hmc::ui::RunMode::Always => true,
            hmc::ui::RunMode::Once => !ui_done(c, &seq.name)?,
            hmc::ui::RunMode::Manual => false,
        };
        if due {
            run_ui_seq(c, seq, false)?;
        }
    }
    Ok(())
}

/// How the running VM differs from the declared display, network and dirs (empty: nothing to restart for). The
/// running `tart run` process is the truth; without one (started some other way) the state record stands in.
fn run_drift(c: &Ctx) -> Result<Vec<String>, String> {
    let m = &c.decl;
    let rec = with_state(c, |st| st.section("machines").get(&m.name).cloned())?;
    let rs = |k: &str| rec.as_ref().and_then(|r| r.get(k)).and_then(Value::as_str).map(String::from);
    let (display, network, names) = match c.drv.running_flags(&m.name) {
        Some(f) => (Some(f.display), Some(f.network), Some(f.dirs.into_iter().collect::<Vec<_>>())),
        None => (
            rs("display"),
            Some(rs("network").unwrap_or_else(|| "nat".into())),
            rec.as_ref().and_then(|r| r.get("dirs")).and_then(Value::as_object).map(|o| o.keys().cloned().collect()),
        ),
    };
    let mut d = Vec::new();
    if let Some(x) = display.filter(|x| *x != m.display) {
        d.push(format!("display {x} -> {}", m.display));
    }
    if let Some(x) = network.filter(|x| *x != m.network) {
        d.push(format!("network {x} -> {}", m.network));
    }
    let want: Vec<String> = m.dirs.keys().cloned().collect();
    let mut have = names;
    if let Some(h) = have.as_mut() {
        h.sort();
    }
    let mut want_sorted = want.clone();
    want_sorted.sort();
    let paths_moved = rec
        .as_ref()
        .and_then(|r| r.get("dirs"))
        .and_then(Value::as_object)
        .is_some_and(|o| o.iter().any(|(k, v)| m.dirs.get(k).is_some_and(|w| v.as_str() != Some(w.as_str()))));
    if have.is_some_and(|h| h != want_sorted) || paths_moved {
        d.push("dirs changed".to_string());
    }
    Ok(d)
}

fn up(c: &Ctx) -> Result<(), String> {
    let list = c.drv.list().map_err(|e| e.to_string())?;
    let exists = list.iter().any(|v| v.name == c.decl.name);
    if !exists {
        println!("creating {} from {}", c.decl.name, c.decl.image);
        create(c)?;
    }
    let mut restarted = false;
    if list.iter().any(|v| v.name == c.decl.name && v.running) {
        let drift = run_drift(c)?;
        if !drift.is_empty() {
            println!("{}: run flags changed ({}), restarting", c.decl.name, drift.join(", "));
            c.drv.stop(&c.decl.name).map_err(|e| format!("stop: {e}"))?;
            restarted = true;
        }
    }
    let bootstrap = bootstrap_due(c)?;
    boot(c, bootstrap.is_empty())?;
    if !bootstrap.is_empty() {
        for seq in &bootstrap {
            run_ui_seq(c, seq, false)?;
        }
        wait_exec(c)?;
    }
    if restarted {
        let m = &c.decl;
        with_state(c, |st| {
            if let Some(o) = st.section_mut("machines").get_mut(&m.name).and_then(Value::as_object_mut) {
                let dirs: serde_json::Map<String, Value> = m.dirs.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
                o.insert("display".into(), json!(m.display));
                o.insert("network".into(), json!(m.network));
                o.insert("dirs".into(), json!(dirs));
            }
        })?;
    }
    ensure_vnc_proxy(c)?;
    provision_and_secrets(c)?;
    run_pending_ui(c)?;
    println!("{}: up", c.decl.name);
    Ok(())
}

fn ls(only: Option<String>) -> Result<(), String> {
    let decls = load_decls()?;
    let dir = state_path().parent().map(Path::to_path_buf).unwrap_or_default();
    let drv = hmc::Tart::new(&dir);
    let list = drv.list().map_err(|e| e.to_string())?;
    let mut shown = 0;
    for m in decls.iter().filter(|m| only.as_deref().is_none_or(|o| o == m.name)) {
        shown += 1;
        let info = list.iter().find(|v| v.name == m.name);
        let state = match info {
            None => "absent",
            Some(v) if v.running => "running",
            Some(_) => "stopped",
        };
        let ip = if state == "running" { drv.ip(&m.name).unwrap_or_default() } else { String::new() };
        let mem = m.memory_mb.map_or("-".into(), |x| format!("{}G", x / 1024));
        println!(
            "{} {state} {} cpu={} mem={mem} disk={} {}",
            m.name,
            m.image,
            m.cpu.map_or("-".into(), |c| c.to_string()),
            m.disk_gb.map_or("-".into(), |d| format!("{d}G")),
            ip
        );
    }
    match only {
        Some(o) if shown == 0 => Err(format!("no machine {o} declared in the manifest")),
        _ => Ok(()),
    }
}

fn reset(c: &Ctx) -> Result<(), String> {
    let list = c.drv.list().map_err(|e| e.to_string())?;
    if let Some(v) = list.iter().find(|v| v.name == c.decl.name) {
        if v.running {
            c.drv.stop(&c.decl.name).map_err(|e| format!("stop: {e}"))?;
        }
        c.drv.delete(&c.decl.name).map_err(|e| format!("delete: {e}"))?;
    }
    with_state(c, |st| {
        st.section_mut("machines").shift_remove(&c.decl.name);
    })?;
    up(c)
}

fn exit_code(rc: i32) -> ExitCode {
    ExitCode::from(rc.clamp(0, 255) as u8)
}

pub fn machine(kind: MachineKind) -> ExitCode {
    set_path();
    let r: Result<ExitCode, String> = (|| match kind {
        MachineKind::Ls { name } => ls(name).map(|_| ExitCode::SUCCESS),
        MachineKind::Up { name } => up(&ctx(&name)?).map(|_| ExitCode::SUCCESS),
        MachineKind::Down { name } => {
            let c = ctx(&name)?;
            let running = c.drv.list().map_err(|e| e.to_string())?.iter().any(|v| v.name == name && v.running);
            if running {
                c.drv.stop(&name).map_err(|e| e.to_string())?;
            }
            println!("{name}: {}", if running { "stopped" } else { "already stopped" });
            Ok(ExitCode::SUCCESS)
        }
        MachineKind::Reset { name } => reset(&ctx(&name)?).map(|_| ExitCode::SUCCESS),
        MachineKind::Exec { name, argv } => {
            let c = ctx(&name)?;
            let rc = c.drv.exec_inherit(&name, &argv).map_err(|e| e.to_string())?;
            Ok(exit_code(rc))
        }
        MachineKind::Ui { name, sequence, force } => {
            let c = ctx(&name)?;
            let seq = c.decl.ui.iter().find(|s| s.name == sequence).ok_or_else(|| {
                let known: Vec<&str> = c.decl.ui.iter().map(|s| s.name.as_str()).collect();
                format!("machine {name} declares no ui sequence {sequence} (declared: {})", if known.is_empty() { "none".into() } else { known.join(", ") })
            })?;
            let running = c.drv.list().map_err(|e| e.to_string())?.iter().any(|v| v.name == name && v.running);
            if !running {
                return Err(format!("machine {name} is not running (machine up {name})"));
            }
            run_ui_seq(&c, seq, force)?;
            Ok(ExitCode::SUCCESS)
        }
        MachineKind::Answer { name, var, value } => {
            let c = ctx(&name)?;
            let asks = c.decl.ui.iter().flat_map(|q| q.steps.iter()).any(|st| matches!(st, hmc::ui::Step::Ask { into, .. } if *into == var));
            if !asks {
                return Err(format!("machine {name} has no ui step that asks into {var}"));
            }
            let v = match value {
                Some(v) => v,
                None if std::io::stdin().is_terminal() => hmc::ui::read_hidden(&format!("value for {var}")).map_err(|e| e.to_string())?,
                None => {
                    let mut b = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut b).map_err(|e| e.to_string())?;
                    b.trim_end_matches(['\r', '\n']).to_string()
                }
            };
            hmc::ui::write_answer(&c.drv, &name, &var, &v).map_err(|e| e.to_string())?;
            println!("{name}: answer for {var} saved (read once, then deleted)");
            Ok(ExitCode::SUCCESS)
        }
        MachineKind::Vnc { name, show_password } => vnc_cmd(&ctx(&name)?, show_password).map(|_| ExitCode::SUCCESS),
        MachineKind::VncProxy { name } => {
            let c = ctx(&name)?;
            let port = c.decl.vnc_port.ok_or_else(|| format!("machine {name} declares no vnc_port"))?;
            hmc::vnc_endpoint::run_proxy(port, c.drv.vnc_file(&name)).map_err(|e| e.to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        MachineKind::Ssh { name } => {
            let c = ctx(&name)?;
            let rc = c.drv.shell(&name).map_err(|e| e.to_string())?;
            Ok(exit_code(rc))
        }
        MachineKind::Screenshot { name, out } => {
            let c = ctx(&name)?;
            if c.decl.is_linux() && c.decl.display == "none" {
                return Err(format!("machine {name} is a Linux guest with display: none, there is no screen to capture"));
            }
            let png = c.drv.screenshot(&name).map_err(|e| e.to_string())?;
            match out {
                Some(p) => {
                    std::fs::write(&p, &png).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                    println!("{}", p.display());
                }
                None if std::io::stdout().is_terminal() => {
                    let p = PathBuf::from(format!("{name}-screenshot.png"));
                    std::fs::write(&p, &png).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                    println!("{}", p.display());
                }
                None => {
                    let mut o = std::io::stdout().lock();
                    o.write_all(&png).and_then(|_| o.flush()).map_err(|e| format!("cannot write stdout: {e}"))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        MachineKind::Secrets { kind } => match kind {
            SecretsKind::Export { name, out } => {
                let c = ctx(&name)?;
                let s = secrets_spec(&c.decl).ok_or_else(|| format!("machine {name} declares no secrets"))?;
                let tar = hmc::secrets::export(&s).map_err(|e| e.to_string())?;
                let p = out.unwrap_or_else(|| PathBuf::from(format!("{name}.secrets.tar")));
                std::fs::write(&p, &tar).map_err(|e| format!("cannot write {}: {e}", p.display()))?;
                println!("{} ({} bytes, every secret age-encrypted)", p.display(), tar.len());
                Ok(ExitCode::SUCCESS)
            }
            SecretsKind::Import { name, file } => {
                let c = ctx(&name)?;
                let s = secrets_spec(&c.decl).ok_or_else(|| format!("machine {name} declares no secrets"))?;
                match file {
                    Some(f) => {
                        let tar = std::fs::read(&f).map_err(|e| format!("cannot read {}: {e}", f.display()))?;
                        hmc::secrets::import(&c.drv, &name, &s, &tar).map_err(|e| e.to_string())?;
                    }
                    None => {
                        hmc::secrets::sync(&c.drv, &name, &s).map_err(|e| e.to_string())?;
                    }
                }
                println!("{name}: secrets imported");
                Ok(ExitCode::SUCCESS)
            }
        },
    })();
    r.unwrap_or_else(|e| fail(&e))
}
