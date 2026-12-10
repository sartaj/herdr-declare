//! `inbox` (alias `mail`): agent-to-agent messages (the intercom). Agents send with `inbox send`/`inbox reply`; a
//! message reaches a Claude or Codex agent through its hooks (`hook inbox`, installed once with `inbox install-hooks`),
//! never by typing into a front agent's pane. See docs/agent-intercom.md.
use clap::Subcommand;
use hd_herdr::Client;
use hd_manifest as hm;
use hd_queue::inbox::{render, InboxEntry, LEASE_BEAT};
use hd_queue::{InboxStore, Intercom};
use serde_json::{json, Map, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

#[derive(Subcommand)]
pub enum InboxCmd {
    /// Send a message to another agent. Prints the id and how it will reach them
    Send {
        #[arg(long)]
        to: String,
        /// Sender (default: HERDR_AGENT, else the agent in this pane). Scripts pass a fixed name, e.g. imessage
        #[arg(long)]
        from: Option<String>,
        /// The message this answers (puts it in the same thread)
        #[arg(long)]
        re: Option<String>,
        /// The text; `-` reads stdin
        text: String,
    },
    /// Answer a message: goes to its sender, in its thread
    Reply {
        id: String,
        #[arg(long)]
        from: Option<String>,
        text: String,
    },
    /// Your undelivered messages, marked delivered (--peek: leave them pending)
    #[command(alias = "inbox")]
    List {
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        peek: bool,
        #[arg(long)]
        json: bool,
    },
    /// A whole conversation
    Thread {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// All messages, newest last (the readable-on-demand view; --follow keeps printing)
    Log {
        /// Only messages from or to this agent
        #[arg(long)]
        agent: Option<String>,
        #[arg(short = 'n', long, default_value_t = 40)]
        lines: usize,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        follow: bool,
    },
    /// Retry pending messages for agents with no hook waiter (typed only into idle, unfocused, non-front panes)
    Relay,
    /// Add (or --remove) inbox hooks for installed Claude and Codex runtimes
    InstallHooks {
        /// Override the Claude settings path (Claude only unless --codex-settings is also given)
        #[arg(long)]
        settings: Option<PathBuf>,
        /// Override the Codex hooks.json path (Codex only unless --settings is also given)
        #[arg(long)]
        codex_settings: Option<PathBuf>,
        /// The herdr-declare binary the hooks run (default: this one)
        #[arg(long)]
        bin: Option<PathBuf>,
        #[arg(long)]
        remove: bool,
    },
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("inbox: {msg}");
    ExitCode::from(1)
}

/// The declared intercom, or a disabled default when the manifest cannot be read.
pub fn intercom() -> Intercom {
    intercom_or_why().0
}

/// The intercom and, when the manifest could not be read, why (so `send` can say so instead of "off").
fn intercom_or_why() -> (Intercom, Option<String>) {
    let mut why = None;
    let d = match hm::read_manifest(&hm::config_path(None)) {
        Ok(m) => m.intercom(),
        Err(e) => {
            why = Some(e.to_string());
            let path = hm::legacy_mail_log(
                hm::inbox_env().map(PathBuf::from).unwrap_or_else(|| hm::repo_root().join(hm::DECLARED_DIR).join("inbox.jsonl")),
            );
            hm::IntercomDecl { enabled: false, path, front: vec![], liaison: None, direct: vec![], notify: false }
        }
    };
    (from_decl(&d), why)
}

fn off(why: &Option<String>) -> ExitCode {
    match why {
        Some(w) => fail(format!("cannot read the manifest, so the intercom is off: {}", w.lines().next().unwrap_or(w))),
        None => fail("the intercom is off: add an `intercom:` block to the manifest"),
    }
}

pub fn from_decl(d: &hm::IntercomDecl) -> Intercom {
    Intercom {
        enabled: d.enabled,
        path: d.path.clone(),
        front: d.front.clone(),
        liaison: d.liaison.clone(),
        direct: d.direct.clone(),
        notify: d.notify,
    }
}

/// The sender for `send`/`reply`. From inside a herdr pane, `--from` may only name the agent in that pane: an agent
/// cannot write as another agent, or as an owner relay (`queue`, `imessage`), whose lines carry the owner's words.
/// Scripts outside herdr (launchd, systemd) pass any name.
fn sender(explicit: Option<&str>, client: &Client) -> Result<String, String> {
    if let Some(f) = explicit
        && std::env::var("HERDR_PANE_ID").is_ok_and(|p| !p.is_empty())
        && let Some((pane_agent, _)) = hd_queue::resolve_agent(None, client)
        && pane_agent != f
    {
        return Err(format!("this pane is {pane_agent}; it cannot send as {f}"));
    }
    me(explicit, client)
}

fn me(explicit: Option<&str>, client: &Client) -> Result<String, String> {
    hd_queue::resolve_agent(explicit, client)
        .map(|(n, _)| n)
        .ok_or_else(|| "cannot tell which agent you are: pass --from/--agent, or run inside a herdr pane (HERDR_AGENT / HERDR_PANE_ID)".into())
}

fn text_arg(t: String) -> Result<String, String> {
    if t == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
        return Ok(s);
    }
    Ok(t)
}

fn entry_json(e: &InboxEntry) -> Value {
    let mut v = serde_json::to_value(&e.msg).unwrap_or(Value::Null);
    if let Some(o) = v.as_object_mut() {
        o.insert("status".into(), json!(e.status()));
        o.insert("delivered_via".into(), json!(e.delivered.as_ref().map(|d| d.0.clone())));
        o.insert("delivered_at".into(), json!(e.delivered.as_ref().map(|d| d.1.clone())));
    }
    v
}

fn line(e: &InboxEntry) -> String {
    let m = &e.msg;
    let to = match &m.for_agent {
        Some(f) => format!("{} (for {f})", m.to),
        None => m.to.clone(),
    };
    let re = m.re.as_deref().map(|r| format!(" re {r}")).unwrap_or_default();
    let st = match &e.delivered {
        Some((via, _)) => format!("delivered/{via}"),
        None => "pending".into(),
    };
    format!("{} {} {} -> {to}{re} [{st}] {}", m.id, m.ts, m.from, m.text.replace('\n', " "))
}

pub fn run(sub: InboxCmd) -> ExitCode {
    let (ic, why) = intercom_or_why();
    let client = Client::new();
    match sub {
        InboxCmd::Send { to, from, re, text } => {
            if !ic.enabled {
                return off(&why);
            }
            let from = match sender(from.as_deref(), &client) {
                Ok(f) => f,
                Err(e) => return fail(e),
            };
            let text = match text_arg(text) {
                Ok(t) => t,
                Err(e) => return fail(e),
            };
            match ic.send(&client, &from, &to, re.as_deref(), &text) {
                Ok((m, d)) => {
                    let routed = m.for_agent.as_deref().map(|f| format!(" (for {f}, via its liaison)")).unwrap_or_default();
                    println!("{} to {}{routed}: {d}", m.id, m.to);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        InboxCmd::Reply { id, from, text } => {
            if !ic.enabled {
                return off(&why);
            }
            let Some(orig) = ic.store().get(&id) else { return fail(format!("no message {id}")) };
            let from = match sender(from.as_deref(), &client) {
                Ok(f) => f,
                Err(e) => return fail(e),
            };
            // answering a message that came to you for someone else (a liaison) still goes back to its sender
            let to = if orig.msg.from == from { orig.msg.to.clone() } else { orig.msg.from.clone() };
            let text = match text_arg(text) {
                Ok(t) => t,
                Err(e) => return fail(e),
            };
            match ic.send(&client, &from, &to, Some(&orig.msg.id), &text) {
                Ok((m, d)) => {
                    println!("{} to {} (thread {}): {d}", m.id, m.to, m.thread);
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        InboxCmd::List { agent, peek, json } => {
            let who = match me(agent.as_deref(), &client) {
                Ok(f) => f,
                Err(e) => return fail(e),
            };
            let st = ic.store();
            let ms = if peek { Ok(st.pending_for(&who)) } else { st.claim(&who, "read") };
            match ms {
                Ok(ms) if json => {
                    println!("{}", serde_json::to_string(&ms).unwrap_or_default());
                    ExitCode::SUCCESS
                }
                Ok(ms) if ms.is_empty() => {
                    println!("no messages for {who}");
                    ExitCode::SUCCESS
                }
                Ok(ms) => {
                    println!("{}", render(&ms, &ic.direct));
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        InboxCmd::Thread { id, json } => {
            let es = ic.store().thread(&id);
            if es.is_empty() {
                return fail(format!("no message {id}"));
            }
            if json {
                println!("{}", Value::Array(es.iter().map(entry_json).collect()));
            } else {
                for e in &es {
                    println!("{}", line(e));
                }
            }
            ExitCode::SUCCESS
        }
        InboxCmd::Log { agent, lines, json, follow } => log(&ic.store(), agent.as_deref(), lines, json, follow),
        InboxCmd::Relay => {
            if !ic.enabled {
                return ExitCode::SUCCESS;
            }
            for l in ic.relay(&client) {
                println!("{l}");
            }
            ExitCode::SUCCESS
        }
        InboxCmd::InstallHooks { settings, codex_settings, bin, remove } => install_hooks(settings, codex_settings, bin, remove),
    }
}

fn log(st: &InboxStore, agent: Option<&str>, n: usize, json: bool, follow: bool) -> ExitCode {
    let keep = |e: &InboxEntry| agent.is_none_or(|a| e.msg.from == a || e.msg.to == a || e.msg.for_agent.as_deref() == Some(a));
    let show = |es: &[InboxEntry]| {
        for e in es {
            if json {
                println!("{}", entry_json(e));
            } else {
                println!("{}", line(e));
            }
        }
    };
    let es: Vec<InboxEntry> = st.entries().into_iter().filter(|e| keep(e)).collect();
    show(&es[es.len().saturating_sub(n)..]);
    if !follow {
        return ExitCode::SUCCESS;
    }
    // follow: print each new message once (deliveries do not reprint)
    let mut seen: usize = st.entries().len();
    let mut stamp = st.stamp();
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let s = st.stamp();
        if s == stamp {
            continue;
        }
        stamp = s;
        let all = st.entries();
        let new: Vec<InboxEntry> = all.iter().skip(seen).filter(|e| keep(e)).cloned().collect();
        seen = all.len();
        show(&new);
    }
}

// ---------- the hook ----------

/// `hook inbox --root <repo> [--agent <name>]` (`hook mail` is the old spelling), parsed by hand in main so it can
/// never fail with a usage error: an exit code 2 from an asyncRewake hook would wake the agent. SessionStart and Stop
/// wait (in the background, as an asyncRewake hook) until a message arrives, then print it to stderr and exit 2 so Claude Code wakes the model with it.
/// UserPromptSubmit hands over anything pending as additional context. Every other case exits 0 silently.
pub fn hook(agent: Option<String>) -> ExitCode {
    if env_either("HERDR_DECLARE_INBOX_HOOK", "HERDR_DECLARE_MAIL_HOOK").as_deref() == Some("0") {
        return ExitCode::SUCCESS;
    }
    let mut input = String::new();
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut input);
    let v: Value = serde_json::from_str(&input).unwrap_or(Value::Null);
    let event = v["hook_event_name"].as_str().unwrap_or_default().to_string();
    let ic = intercom();
    if !ic.enabled {
        return ExitCode::SUCCESS;
    }
    let client = Client::new().with_timeout(Duration::from_secs(3));
    let Ok(agent) = me(agent.as_deref(), &client) else { return ExitCode::SUCCESS };
    let st = ic.store();
    let codex = match std::env::var("HERDR_DECLARE_HOOK_RUNTIME").as_deref() {
        Ok("codex") => true,
        Ok("claude") => false,
        _ => v.get("turn_id").is_some() || std::env::var_os("CODEX_THREAD_ID").is_some(),
    };
    if codex && INBOX_EVENTS.contains(&event.as_str()) {
        // Do not create an indefinite continuation loop within a single turn.
        if event == "Stop" && v["stop_hook_active"].as_bool() == Some(true) {
            return ExitCode::SUCCESS;
        }
        if let Ok(ms) = st.claim(&agent, "hook") && !ms.is_empty() {
            let context = render(&ms, &ic.direct);
            let out = if event == "Stop" {
                json!({"decision": "block", "reason": context})
            } else {
                json!({"hookSpecificOutput": {"hookEventName": event, "additionalContext": context}})
            };
            println!("{out}");
        }
        return ExitCode::SUCCESS;
    }
    match event.as_str() {
        "UserPromptSubmit" => {
            if let Ok(ms) = st.claim(&agent, "hook")
                && !ms.is_empty()
            {
                let out = json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": render(&ms, &ic.direct)}});
                println!("{out}");
            }
            ExitCode::SUCCESS
        }
        "SessionStart" | "Stop" => waiter(&st, &agent, &ic.direct),
        _ => ExitCode::SUCCESS,
    }
}

/// The nearest ancestor that is a Claude Code process, and whether it runs interactively. A print-mode run
/// (`claude -p`) does not background asyncRewake hooks, so waiting there would hang it: those get None.
fn claude_owner() -> Option<u32> {
    let mut pid = std::os::unix::process::parent_id();
    let first = pid;
    for _ in 0..8 {
        if pid <= 1 {
            break;
        }
        let out = std::process::Command::new("ps").args(["-o", "ppid=,command=", "-p", &pid.to_string()]).output().ok()?;
        let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let (pp, cmd) = t.split_once(char::is_whitespace).map(|(a, b)| (a.trim(), b.trim())).unwrap_or((t.as_str(), ""));
        let words: Vec<&str> = cmd.split_whitespace().collect();
        let is_claude = words.iter().take(2).any(|w| {
            let b = Path::new(w).file_name().and_then(|f| f.to_str()).unwrap_or("");
            b == "claude" || w.contains("/claude/versions/") || w.contains("@anthropic-ai/claude-code")
        });
        if is_claude {
            if words.iter().any(|w| *w == "-p" || *w == "--print") {
                return None;
            }
            return Some(pid);
        }
        pid = pp.parse().unwrap_or(0);
    }
    Some(first) // no Claude process found: wait for our parent instead
}

fn alive(pid: u32) -> bool {
    // SAFETY: kill with signal 0 only checks that the process exists
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// An env var under its new name, else under the old `HERDR_DECLARE_MAIL_*` name.
fn env_either(new: &str, old: &str) -> Option<String> {
    std::env::var(new).ok().or_else(|| std::env::var(old).ok())
}

fn waiter(st: &InboxStore, agent: &str, relays: &[String]) -> ExitCode {
    let Some(owner) = claude_owner() else { return ExitCode::SUCCESS };
    // one waiter per agent: a second one (every Stop starts one) leaves at once
    let Ok(Some(_lock)) = st.waiter_lock(agent) else { return ExitCode::SUCCESS };
    let max = env_either("HERDR_DECLARE_INBOX_WAIT_MAX", "HERDR_DECLARE_MAIL_WAIT_MAX")
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(23 * 3600 + 50 * 60));
    let start = Instant::now();
    let mut beat: Option<Instant> = None;
    let mut stamp = None;
    let mut scanned = Instant::now();
    loop {
        if beat.is_none_or(|b| b.elapsed() >= LEASE_BEAT) {
            let _ = st.touch_lease(agent);
            beat = Some(Instant::now());
        }
        if !alive(owner) || start.elapsed() >= max {
            st.drop_lease(agent);
            return ExitCode::SUCCESS;
        }
        let s = st.stamp();
        if stamp != Some(s) || scanned.elapsed() >= Duration::from_secs(30) {
            stamp = Some(s);
            scanned = Instant::now();
            if !st.pending_for(agent).is_empty()
                && let Ok(ms) = st.claim(agent, "hook")
                && !ms.is_empty()
            {
                st.drop_lease(agent);
                let who: Vec<&str> = ms.iter().map(|m| m.from.as_str()).collect();
                println!("{}", json!({"rewakeSummary": format!("inbox: {} from {}", ms.len(), who.join(", "))}));
                eprintln!("{}", render(&ms, relays));
                return ExitCode::from(2);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

// ---------- installing the hooks ----------

/// Remember the managed repo for `inbox` commands run without `--root` (agents in worktrees); `--remove` forgets it
/// when it points here (the old `mail-root` file too). `HERDR_DECLARE_CONFIG_DIR` moves the file.
fn record_root(root: &Path, remove: bool) {
    let f = crate::root::inbox_root_file();
    if remove {
        for f in [&f, &crate::root::legacy_mail_root_file()] {
            if std::fs::read_to_string(f).is_ok_and(|t| Path::new(t.trim()) == root) {
                let _ = std::fs::remove_file(f);
            }
        }
        return;
    }
    // the old file is superseded: drop it so a stale root cannot linger
    let _ = std::fs::remove_file(crate::root::legacy_mail_root_file());
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    match std::fs::write(&f, format!("{}\n", root.display())) {
        Ok(()) => println!("inbox commands default to root {} ({})", root.display(), f.display()),
        Err(e) => eprintln!("inbox: cannot record the root in {}: {e}", f.display()),
    }
}

fn is_ours(h: &Value, bin: &Path) -> bool {
    h["command"].as_str().is_some_and(|c| {
        // `hook mail` is the pre-rename spelling: it is replaced, never kept next to `hook inbox`
        let Some((exe, _)) = c.split_once(" hook inbox --root ").or_else(|| c.split_once(" hook mail --root ")) else { return false };
        // Current commands carry an explicit runtime marker. Recognize the old
        // installer format too, without removing unrelated shell snippets.
        exe.starts_with("HERDR_DECLARE_HOOK_RUNTIME=claude ")
            || exe.starts_with("HERDR_DECLARE_HOOK_RUNTIME=codex ")
            || exe == quote(&bin.to_string_lossy())
            || exe.trim_end_matches('\'').rsplit('/').next() == Some("herdr-declare")
    })
}

fn quote(p: &str) -> String {
    if p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+@:".contains(c)) {
        p.to_string()
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

/// One logical inbox declaration, adapted to each runtime's delivery semantics.
const INBOX_EVENTS: [&str; 3] = ["SessionStart", "Stop", "UserPromptSubmit"];

fn wanted(bin: &str, root: &str, codex: bool) -> Vec<(&'static str, Value)> {
    let cmd = format!("{} hook inbox --root {}", quote(bin), quote(root));
    INBOX_EVENTS.iter().map(|&event| {
        let hook = if codex {
            json!({"type": "command", "command": format!("HERDR_DECLARE_HOOK_RUNTIME=codex {cmd}"), "timeout": 15})
        } else if event == "UserPromptSubmit" {
            json!({"type": "command", "command": format!("HERDR_DECLARE_HOOK_RUNTIME=claude {cmd}"), "timeout": 15})
        } else {
            json!({"type": "command", "command": format!("HERDR_DECLARE_HOOK_RUNTIME=claude {cmd}"), "asyncRewake": true, "timeout": 86400,
                "rewakeSummary": "agent inbox"})
        };
        (event, json!({"hooks": [hook]}))
    }).collect()
}

fn cli_available(name: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(d.join(name)).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }))
}

fn install_hooks(settings: Option<PathBuf>, codex_settings: Option<PathBuf>, bin: Option<PathBuf>, remove: bool) -> ExitCode {
    let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
    let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".codex"));
    let explicit = settings.is_some() || codex_settings.is_some();
    let mut paths = vec![];
    for (name, override_path, default_path, codex) in [
        ("claude", settings, home.join(".claude/settings.json"), false),
        ("codex", codex_settings, codex_home.join("hooks.json"), true),
    ] {
        if let Some(path) = override_path {
            paths.push((path, codex));
        } else if !explicit && (cli_available(name) || (remove && default_path.exists())) {
            paths.push((default_path, codex));
        }
    }
    if paths.is_empty() {
        return fail("no Claude or Codex CLI found; pass --settings or --codex-settings to install explicitly");
    }
    let bin = bin.or_else(|| std::env::current_exe().ok()).unwrap_or_default();
    let bin = std::path::absolute(&bin).unwrap_or(bin);
    let root = hm::repo_root();
    for (path, codex) in paths {
        let code = install_hook_file(&path, &bin, &root, codex, remove);
        if code != ExitCode::SUCCESS {
            return code;
        }
    }
    record_root(&root, remove);
    ExitCode::SUCCESS
}

fn install_hook_file(path: &Path, bin: &Path, root: &Path, codex: bool, remove: bool) -> ExitCode {
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return fail(format!("{}: {e}", path.display())),
    };
    let mut doc: Value = match &existing {
        None => Value::Object(Map::new()),
        Some(t) => match serde_json::from_str::<Value>(t) {
            Ok(v @ Value::Object(_)) => v,
            _ => return fail(format!("{} is not a JSON object; left alone", path.display())),
        },
    };
    let before = doc.clone();
    let want = if remove { vec![] } else { wanted(&bin.to_string_lossy(), &root.to_string_lossy(), codex) };
    let Some(obj) = doc.as_object_mut() else { return fail("settings is not an object") };
    let hooks = obj.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
    let Some(hm_) = hooks.as_object_mut() else { return fail("settings `hooks` is not an object; left alone") };
    for ev in INBOX_EVENTS {
        if hm_.get(ev).is_some_and(|v| !v.is_array()) {
            return fail(format!("{}: invalid {ev} hook groups; left alone", path.display()));
        }
        let mut removed = false;
        if let Some(arr) = hm_.get_mut(ev).and_then(|a| a.as_array_mut()) {
            if let Some((_, desired)) = want.iter().find(|(e, _)| *e == ev)
                && arr.iter().filter(|g| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| is_ours(h, bin)))).count() == 1
                && arr.contains(desired)
            {
                continue;
            }
            arr.retain_mut(|g| {
                if let Some(hs) = g.get_mut("hooks").and_then(|h| h.as_array_mut()) {
                    let before = hs.len();
                    hs.retain(|h| !is_ours(h, bin));
                    removed |= before != hs.len();
                    return before == hs.len() || !hs.is_empty();
                }
                true
            });
        }
        if let Some((_, g)) = want.iter().find(|(e, _)| *e == ev) {
            let arr = hm_.entry(ev).or_insert_with(|| Value::Array(vec![]));
            if let Some(a) = arr.as_array_mut() {
                a.push(g.clone());
            }
        }
        if removed && hm_.get(ev).and_then(|a| a.as_array()).is_some_and(|a| a.is_empty()) {
            hm_.shift_remove(ev);
        }
    }
    if hm_.is_empty() && before.get("hooks").and_then(Value::as_object).is_none_or(|h| !h.is_empty()) {
        obj.shift_remove("hooks");
    }
    if doc == before && (existing.is_some() || remove) {
        println!("unchanged {}", path.display());
        return ExitCode::SUCCESS;
    }
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    text.push('\n');
    let tmp = path.with_extension(format!("json.tmp{}", std::process::id()));
    match std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &path)) {
        Ok(()) => {
            println!("{} inbox hooks in {} (root {})", if remove { "removed" } else { "wrote" }, path.display(), root.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            fail(format!("cannot write {}: {e}", path.display()))
        }
    }
}
