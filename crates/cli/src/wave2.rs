//! Wiring for queue, keys, open, export, action and startup (wave 2). Kept apart from main.rs
//! so the other builders' edits to it do not collide.
use hd_extras as ex;
use hd_herdr::{Client, PluginPaneOpen};
use hd_manifest as hm;
use hd_queue::{Filter, QueueClient, StubQueue};
use serde_json::{json, Map, Value};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::ExitCode;

pub struct KeysArgs {
    pub apply: bool,
    pub herdr_config: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
    pub reload: bool,
    pub no_reload: bool,
}

fn manifest(path: Option<&std::path::Path>) -> Result<hm::Manifest, ExitCode> {
    let p = hm::config_path(path);
    hm::read_manifest(&p).map_err(|e| {
        eprintln!("INVALID {}:\n{e}", p.display());
        ExitCode::from(1)
    })
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("{msg}");
    ExitCode::from(1)
}

pub fn keys(a: KeysArgs) -> ExitCode {
    let m = match manifest(a.manifest.as_deref()) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let real = ex::default_config_path();
    let cfg = a.herdr_config.clone().unwrap_or_else(|| real.clone());
    if !a.apply {
        return match ex::plan_keys(&m, &cfg) {
            Ok(lines) if lines.is_empty() => {
                println!("keys: up to date ({} bindings)", m.keys().len());
                ExitCode::SUCCESS
            }
            Ok(lines) => {
                for l in lines {
                    println!("{} {}", l.mark, l.text);
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!("! keys: {e}")),
        };
    }
    let out = match ex::apply_keys(&m, &cfg) {
        Ok(o) => o,
        Err(e) => return fail(e),
    };
    println!("keys: {} ({} bindings, sha {})", if out.changed { "written" } else { "unchanged" }, out.bindings.len(), if out.sha.is_empty() { "-" } else { &out.sha[..12] });
    // reload only the real config (or when asked); a scratch copy never reloads herdr
    let reload = !a.no_reload && (a.reload || cfg == real);
    if out.changed && reload {
        match Client::new().reload_config() {
            Ok(r) if r.status == "applied" && r.diagnostics.is_empty() => {}
            Ok(r) => return fail(format!("! keys: herdr reload-config reported: {} {:?}", r.status, r.diagnostics)),
            Err(e) => return fail(format!("! keys: herdr reload-config reported: {e}")),
        }
    }
    ExitCode::SUCCESS
}

pub fn open(world: Option<String>, worktree: Option<String>, dry: bool, pick: bool) -> ExitCode {
    let m = match manifest(None) {
        Ok(m) => m,
        Err(c) => return c,
    };
    let name = match world {
        Some(w) if !pick => w,
        _ => {
            let worlds = m.worlds();
            if worlds.is_empty() {
                return fail("open: no worlds declared in the manifest");
            }
            for (i, w) in worlds.iter().enumerate() {
                println!("{}  {}  ({})", i + 1, w.name, w.cwd);
            }
            print!("world: ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            let _ = std::io::stdin().lock().read_line(&mut line);
            let line = line.trim();
            match line.parse::<usize>().ok().and_then(|n| worlds.get(n.wrapping_sub(1))) {
                Some(w) => w.name.clone(),
                None if !line.is_empty() => line.to_string(),
                None => return ExitCode::SUCCESS,
            }
        }
    };
    match ex::open_world(&m, &name, worktree.as_deref(), dry) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("open: {e}")),
    }
}

pub fn export(plugins: bool) -> ExitCode {
    let m = match manifest(None) {
        Ok(m) => m,
        Err(c) => return c,
    };
    if plugins {
        print!("{}", ex::plugin_list(&m));
        return ExitCode::SUCCESS;
    }
    match Client::new().session_snapshot() {
        Ok(snap) => {
            print!("{}", ex::export(&m, &snap));
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("export: herdr is not answering: {e}")),
    }
}

pub fn queue(popup: bool, seed: bool) -> ExitCode {
    let q = StubQueue::new();
    if seed {
        for i in hd_queue::sample_items() {
            match q.push(&i) {
                Ok(id) => println!("pushed {id}: {}", i.title),
                Err(e) => return fail(format!("queue: {e}")),
            }
        }
        return ExitCode::SUCCESS;
    }
    if popup {
        return match hd_queue::popup(&q) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(format!("queue: {e}")),
        };
    }
    match q.list(&Filter::default()) {
        Ok(items) => {
            println!("{} open ({})", items.len(), q.path().display());
            for i in items {
                println!("{}  {:<8} {}: {}", i.id, i.kind, i.agent, i.title);
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("queue: {e}")),
    }
}

fn find_pane(v: &Value) -> Option<String> {
    match v {
        Value::Object(o) => match o.get("pane_id") {
            Some(Value::String(p)) => Some(p.clone()),
            _ => o.values().find_map(find_pane),
        },
        Value::Array(a) => a.iter().find_map(find_pane),
        _ => None,
    }
}

fn open_pane(c: &Client, entry: &str, extra: Map<String, Value>) -> Result<(), String> {
    c.plugin_pane_open(&PluginPaneOpen { plugin_id: ex::PLUGIN_ID.into(), entrypoint: entry.into(), extra })
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Plugin action entry point (runs without a TTY): open the popup pane, or run apply.
pub fn action(id: &str) -> ExitCode {
    let c = Client::new();
    if id == "apply" {
        let exe = std::env::current_exe().unwrap_or_else(|_| "herdr-declare".into());
        let out = std::process::Command::new(exe).arg("--root").arg(hm::repo_root()).arg("apply").output();
        let (ok, text) = match out {
            Ok(o) => (o.status.success(), String::from_utf8_lossy(&o.stdout).lines().last().unwrap_or("").to_string()),
            Err(e) => (false, e.to_string()),
        };
        let title = if ok { "herdr-declare: apply done" } else { "herdr-declare: apply failed" };
        let _ = c.notification_show(title, Some(&text));
        return if ok { ExitCode::SUCCESS } else { ExitCode::from(1) };
    }
    let Some(entry) = ex::action_entrypoint(id) else {
        return fail(format!("action: unknown action {id}"));
    };
    let mut extra = Map::new();
    if id == "ask-here" {
        let pane = std::env::var("HERDR_PLUGIN_CONTEXT_JSON")
            .ok()
            .and_then(|j| serde_json::from_str::<Value>(&j).ok())
            .and_then(|v| find_pane(&v));
        if let Some(p) = pane {
            extra.insert("env".into(), json!({ "HD_TARGET_PANE": p }));
        }
    }
    match open_pane(&c, entry, extra) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("action {id}: {e}")),
    }
}

/// Plugin startup: doctor (log only, never fails), then the runner pane when the runner is down.
pub fn startup() -> ExitCode {
    let exe = std::env::current_exe().unwrap_or_else(|_| "herdr-declare".into());
    match std::process::Command::new(&exe).arg("--root").arg(hm::repo_root()).arg("doctor").output() {
        Ok(o) => {
            for l in String::from_utf8_lossy(&o.stdout).lines().chain(String::from_utf8_lossy(&o.stderr).lines()) {
                eprintln!("startup doctor: {l}");
            }
        }
        Err(e) => eprintln!("startup doctor: {e}"),
    }
    let live = std::process::Command::new(&exe).arg("--root").arg(hm::repo_root()).args(["runner", "--status"]).status().is_ok_and(|s| s.success());
    if live {
        return ExitCode::SUCCESS;
    }
    let c = Client::new();
    let mut extra = Map::new();
    if let Some(ws) = c.workspace_list().ok().and_then(|l| l.into_iter().find(|w| w.label == "Ops")) {
        extra.insert("workspace_id".into(), json!(ws.workspace_id));
    }
    extra.insert("focus".into(), json!(false));
    match open_pane(&c, "runner", extra) {
        Ok(()) => ExitCode::SUCCESS,
        // startup never fails the plugin load
        Err(e) => {
            eprintln!("startup: runner pane not opened: {e}");
            ExitCode::SUCCESS
        }
    }
}
