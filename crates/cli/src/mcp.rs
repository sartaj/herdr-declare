//! `herdr-declare mcp`: a Model Context Protocol server over stdio (JSON-RPC 2.0, newline-delimited) that lets a
//! parent Claude Code session control declared machines. Every machine tool shells out to this same binary's
//! `machine ...` subcommand, so the server never touches a VM driver, a secret store or the host's herdr itself.
//! The two queue tools (`ask_owner`, `queue_status`) work on the owner-queue log in this process.
//! Logs go to stderr only. Stdout carries protocol messages and nothing else.
use hd_manifest as hm;
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

const SUPPORTED: &[&str] = &["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const OUTPUT_CAP: usize = 64 * 1024;
const COPY_CAP: usize = 64 * 1024 * 1024;
const DEFAULT_TIMEOUT_S: u64 = 120;
const MAX_TIMEOUT_S: u64 = 1800;

/// Test hook: when set, this binary is run instead of `current_exe()` (so a stub can stand in for `machine`).
const SELF_HOOK: &str = "HERDR_DECLARE_MCP_SELF";

pub fn run() -> ExitCode {
    let stdin = std::io::stdin();
    let mut out = std::io::stdout().lock();
    eprintln!("herdr-declare mcp: ready");
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg),
            Err(e) => Some(err_reply(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(r) = reply
            && (writeln!(out, "{r}").is_err() || out.flush().is_err())
        {
            break;
        }
    }
    ExitCode::SUCCESS
}

fn err_reply(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":msg}})
}

fn handle(msg: &Value) -> Option<Value> {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id").cloned();
    let Some(method) = method else {
        // A response or garbage from the client: nothing to do.
        return id.map(|i| err_reply(i, -32600, "invalid request"));
    };
    let Some(id) = id else {
        return None; // notification (notifications/initialized, cancelled, ...)
    };
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let ok = |result: Value| Some(json!({"jsonrpc":"2.0","id":id,"result":result}));
    match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
            let version = if SUPPORTED.contains(&asked) { asked } else { SUPPORTED[0] };
            ok(json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "herdr-declare", "version": env!("CARGO_PKG_VERSION")},
                "instructions": "Control declared macOS VMs. Every machine tool acts on a machine by name; vm_agent_* act only on agents inside that VM. ask_owner files a question or decision for the human owner and returns an id at once; keep working, the answer arrives in your session as '[queue Q<n>] answer: ...'. queue_status reports where an item stands."
            }))
        }
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": tool_defs()})),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            if !tool_defs().iter().any(|t| t["name"] == name) {
                return Some(err_reply(id, -32602, &format!("unknown tool: {name}")));
            }
            eprintln!("herdr-declare mcp: tool {name}");
            let result = match call_tool(name, &args) {
                Ok(content) => json!({"content": content, "isError": false}),
                Err(e) => json!({"content": [{"type":"text","text": e}], "isError": true}),
            };
            ok(result)
        }
        _ => Some(err_reply(id, -32601, &format!("method not found: {method}"))),
    }
}

fn tool_defs() -> Vec<Value> {
    let name = json!({"type":"string","description":"Machine name as declared in the manifest"});
    let simple = |n: &str, d: &str| {
        json!({"name":n,"description":d,"inputSchema":{"type":"object","properties":{"name":name},"required":["name"]}})
    };
    vec![
        json!({"name":"machine_list","description":"List declared machines and their state.","inputSchema":{"type":"object","properties":{}}}),
        simple("machine_up", "Create (if needed) and start a machine."),
        simple("machine_down", "Stop a machine."),
        simple("machine_reset", "Delete the machine and clone it again from its image, keeping the shared folder."),
        json!({"name":"machine_exec","description":"Run a command inside the machine. Output is capped at 64 KB per stream.",
            "inputSchema":{"type":"object","properties":{
                "name":name,
                "argv":{"type":"array","items":{"type":"string"},"minItems":1,"description":"Command and arguments, no shell"},
                "cwd":{"type":"string","description":"Working directory inside the machine"},
                "stdin":{"type":"string","description":"Text fed to the command's stdin"},
                "timeout_s":{"type":"integer","minimum":1,"maximum":MAX_TIMEOUT_S,"default":DEFAULT_TIMEOUT_S}
            },"required":["name","argv"]}}),
        simple("machine_screenshot", "Capture the machine's screen as a PNG image."),
        json!({"name":"machine_copy_in","description":"Copy a host file into the machine. The host path must be under the machine's declared shared folder or the plugin state dir.",
            "inputSchema":{"type":"object","properties":{"name":name,"host_path":{"type":"string"},"guest_path":{"type":"string","description":"Absolute path inside the machine"}},"required":["name","host_path","guest_path"]}}),
        json!({"name":"machine_copy_out","description":"Copy a file from the machine to the host. The host path must be under the machine's declared shared folder or the plugin state dir.",
            "inputSchema":{"type":"object","properties":{"name":name,"guest_path":{"type":"string","description":"Absolute path inside the machine"},"host_path":{"type":"string"}},"required":["name","guest_path","host_path"]}}),
        json!({"name":"vm_agent_send","description":"Send a prompt to a herdr agent running INSIDE the machine. Never reaches agents on the host.",
            "inputSchema":{"type":"object","properties":{"machine":name,"agent":{"type":"string","description":"Agent name or id inside the machine"},"text":{"type":"string"}},"required":["machine","agent","text"]}}),
        json!({"name":"ask_owner","description":"Ask the human owner a question or for a decision. Returns the item id (Q<n>) immediately; keep working. The answer is typed into your session as '[queue Q<n>] answer: accept | ignore | choose:N | respond:TEXT' when you are idle.",
            "inputSchema":{"type":"object","properties":{
                "title":{"type":"string","description":"One line"},
                "body":{"type":"string","description":"Context the owner needs to decide"},
                "options":{"type":"array","items":{"type":"string"},"maxItems":6,"description":"Choices; the owner answers choose:N (1-based)"},
                "kind":{"type":"string","enum":["decision","review","approval","question","fyi"],"description":"Default: decision with options, else question"},
                "priority":{"type":"string","enum":["high","normal"],"default":"normal"},
                "agent":{"type":"string","description":"Your agent name; default from HERDR_AGENT or your pane"}
            },"required":["title"]}}),
        json!({"name":"queue_status","description":"Where a queue item stands: open, answered or relayed, with the answer.",
            "inputSchema":{"type":"object","properties":{"id":{"type":"string","description":"Item id, for example Q7"}},"required":["id"]}}),
        json!({"name":"vm_agent_read","description":"Read recent terminal output of a herdr agent running INSIDE the machine.",
            "inputSchema":{"type":"object","properties":{"machine":name,"agent":{"type":"string"},"lines":{"type":"integer","minimum":1,"maximum":2000,"default":60}},"required":["machine","agent"]}}),
    ]
}

// ---------- argument helpers ----------

fn s_arg<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    match a.get(k).and_then(Value::as_str) {
        Some(v) if !v.is_empty() => Ok(v),
        _ => Err(format!("missing or empty string argument: {k}")),
    }
}

fn ident<'a>(a: &'a Value, k: &str) -> Result<&'a str, String> {
    let v = s_arg(a, k)?;
    if v.starts_with('-') || !v.chars().all(|c| c.is_ascii_alphanumeric() || "._-:".contains(c)) {
        return Err(format!("invalid {k}: use letters, digits, . _ - : and no leading dash"));
    }
    Ok(v)
}

fn guest_path(a: &Value, k: &str) -> Result<String, String> {
    let v = s_arg(a, k)?;
    if !v.starts_with('/') || v.contains('\0') {
        return Err(format!("{k} must be an absolute path inside the machine"));
    }
    Ok(v.to_string())
}

// ---------- running the binary ----------

struct Out {
    stdout: Vec<u8>,
    stdout_truncated: bool,
    stderr: Vec<u8>,
    stderr_truncated: bool,
    rc: Option<i32>,
    timed_out: bool,
}

fn self_exe() -> Result<PathBuf, String> {
    if let Some(p) = std::env::var_os(SELF_HOOK).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    std::env::current_exe().map_err(|e| format!("cannot locate own binary: {e}"))
}

/// The one place an argv for the child is built. It always starts with `machine <sub> <name>`, so nothing a tool
/// does can ever address anything but a declared machine.
fn machine_argv(sub: &str, name: &str, rest: &[String]) -> Vec<String> {
    let mut v = vec!["machine".to_string(), sub.to_string(), name.to_string()];
    v.extend(rest.iter().cloned());
    v
}

/// `machine exec <name> -- <guest argv>`: the only way anything runs in a guest.
fn exec_argv(name: &str, guest: &[String]) -> Vec<String> {
    let mut rest = vec!["--".to_string()];
    rest.extend(guest.iter().cloned());
    machine_argv("exec", name, &rest)
}

fn drain(mut r: impl Read + Send + 'static, cap: usize) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let (mut buf, mut trunc, mut chunk) = (Vec::new(), false, [0u8; 8192]);
        while let Ok(n) = r.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let room = cap.saturating_sub(buf.len());
            if n > room {
                trunc = true;
            }
            buf.extend_from_slice(&chunk[..n.min(room)]);
        }
        (buf, trunc)
    })
}

fn run_child(argv: &[String], stdin: Option<Vec<u8>>, timeout: Duration, cap: usize) -> Result<Out, String> {
    let exe = self_exe()?;
    let mut cmd = Command::new(exe);
    cmd.arg("--root").arg(hm::repo_root());
    cmd.args(argv);
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("cannot start herdr-declare: {e}"))?;
    if let (Some(data), Some(mut si)) = (stdin, child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = si.write_all(&data);
        });
    }
    let so = drain(child.stdout.take().expect("piped"), cap);
    let se = drain(child.stderr.take().expect("piped"), cap);
    let start = Instant::now();
    let (mut rc, mut timed_out) = (None, false);
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                rc = st.code();
                break;
            }
            Ok(None) if start.elapsed() >= timeout => {
                let _ = child.kill();
                let _ = child.wait();
                timed_out = true;
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err(format!("wait failed: {e}")),
        }
    }
    let (stdout, stdout_truncated) = so.join().unwrap_or_default();
    let (stderr, stderr_truncated) = se.join().unwrap_or_default();
    Ok(Out { stdout, stdout_truncated, stderr, stderr_truncated, rc, timed_out })
}

fn text(s: String) -> Value {
    json!({"type":"text","text":s})
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Run a short machine subcommand and return its stdout, or an error carrying stderr.
fn simple(argv: Vec<String>, timeout_s: u64) -> Result<Value, String> {
    let o = run_child(&argv, None, Duration::from_secs(timeout_s), OUTPUT_CAP)?;
    if o.timed_out {
        return Err(format!("timed out after {timeout_s}s"));
    }
    if o.rc != Some(0) {
        return Err(format!("exit {}: {}", o.rc.map_or("signal".into(), |c| c.to_string()), lossy(&o.stderr).trim()));
    }
    let out = lossy(&o.stdout);
    Ok(text(if out.trim().is_empty() { "ok".into() } else { out }))
}

// ---------- tools ----------

fn call_tool(name: &str, a: &Value) -> Result<Vec<Value>, String> {
    match name {
        "machine_list" => simple(vec!["machine".into(), "ls".into()], 60).map(|v| vec![v]),
        "machine_up" => simple(machine_argv("up", ident(a, "name")?, &[]), MAX_TIMEOUT_S).map(|v| vec![v]),
        "machine_down" => simple(machine_argv("down", ident(a, "name")?, &[]), 300).map(|v| vec![v]),
        "machine_reset" => simple(machine_argv("reset", ident(a, "name")?, &[]), MAX_TIMEOUT_S).map(|v| vec![v]),
        "machine_exec" => tool_exec(a),
        "machine_screenshot" => tool_screenshot(a),
        "machine_copy_in" => tool_copy_in(a),
        "machine_copy_out" => tool_copy_out(a),
        "ask_owner" => tool_ask_owner(a),
        "queue_status" => {
            let id = s_arg(a, "id")?;
            let q = crate::queue_cmd::store();
            let e = q.get(id).ok_or_else(|| format!("no item {id}"))?;
            Ok(vec![text(crate::queue_cmd::entry_json(&e).to_string())])
        }
        "vm_agent_send" => {
            let (m, ag, t) = (ident(a, "machine")?, ident(a, "agent")?, s_arg(a, "text")?);
            let g = ["herdr", "agent", "prompt", "--", ag, t].map(String::from);
            simple(exec_argv(m, &g), 120).map(|v| vec![v])
        }
        "vm_agent_read" => {
            let (m, ag) = (ident(a, "machine")?, ident(a, "agent")?);
            let lines = a.get("lines").and_then(Value::as_u64).unwrap_or(60).clamp(1, 2000);
            let g = ["herdr", "agent", "read", ag, "--lines", &lines.to_string()].map(String::from);
            simple(exec_argv(m, &g), 60).map(|v| vec![v])
        }
        _ => Err(format!("unknown tool: {name}")),
    }
}

fn tool_ask_owner(a: &Value) -> Result<Vec<Value>, String> {
    let title = s_arg(a, "title")?.to_string();
    let options: Vec<String> = match a.get("options") {
        None | Some(Value::Null) => Vec::new(),
        Some(v) => v
            .as_array()
            .ok_or("options must be an array of strings")?
            .iter()
            .map(|o| o.as_str().map(String::from).ok_or("options must be an array of strings"))
            .collect::<Result<_, _>>()?,
    };
    let kind = match a.get("kind").and_then(Value::as_str).filter(|k| !k.is_empty()) {
        Some(k) => k.to_string(),
        None => if options.is_empty() { "question" } else { "decision" }.to_string(),
    };
    let n = hd_queue::NewItem {
        kind,
        title,
        body: a.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        options,
        priority: a.get("priority").and_then(Value::as_str).filter(|p| !p.is_empty()).unwrap_or("normal").to_string(),
        ..Default::default()
    };
    if !["high", "normal"].contains(&n.priority.as_str()) {
        return Err("priority must be high or normal".into());
    }
    let agent = a.get("agent").and_then(Value::as_str).filter(|s| !s.is_empty());
    let id = crate::queue_cmd::push(n, agent)?;
    Ok(vec![text(json!({"id": id, "status": "open"}).to_string())])
}

fn tool_exec(a: &Value) -> Result<Vec<Value>, String> {
    let name = ident(a, "name")?;
    let argv: Vec<String> = a
        .get("argv")
        .and_then(Value::as_array)
        .ok_or("argv must be a non-empty array of strings")?
        .iter()
        .map(|v| v.as_str().map(String::from).ok_or("argv must contain only strings"))
        .collect::<Result<_, _>>()?;
    if argv.is_empty() {
        return Err("argv must be a non-empty array of strings".into());
    }
    let timeout_s = a.get("timeout_s").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_S).clamp(1, MAX_TIMEOUT_S);
    let guest = match a.get("cwd").and_then(Value::as_str).filter(|c| !c.is_empty()) {
        Some(cwd) => {
            let mut g: Vec<String> = ["/bin/sh", "-c", "cd \"$1\" && shift && exec \"$@\"", "sh", cwd].map(String::from).to_vec();
            g.extend(argv);
            g
        }
        None => argv,
    };
    let stdin = a.get("stdin").and_then(Value::as_str).map(|s| s.as_bytes().to_vec());
    let o = run_child(&exec_argv(name, &guest), stdin, Duration::from_secs(timeout_s), OUTPUT_CAP)?;
    let result = json!({
        "stdout": lossy(&o.stdout), "stdout_truncated": o.stdout_truncated,
        "stderr": lossy(&o.stderr), "stderr_truncated": o.stderr_truncated,
        "rc": o.rc, "timed_out": o.timed_out,
    });
    Ok(vec![text(result.to_string())])
}

fn tool_screenshot(a: &Value) -> Result<Vec<Value>, String> {
    let name = ident(a, "name")?;
    let o = run_child(&machine_argv("screenshot", name, &[]), None, Duration::from_secs(120), COPY_CAP)?;
    if o.timed_out || o.rc != Some(0) {
        return Err(format!("screenshot failed (rc {:?}): {}", o.rc, lossy(&o.stderr).trim()));
    }
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
    let bytes = if o.stdout.starts_with(PNG) {
        o.stdout
    } else {
        // The subcommand may instead print the path of the PNG it wrote.
        let p = lossy(&o.stdout).trim().to_string();
        std::fs::read(&p).map_err(|_| "screenshot output is neither a PNG nor a readable file path".to_string())?
    };
    if !bytes.starts_with(PNG) {
        return Err("screenshot is not a PNG".into());
    }
    Ok(vec![json!({"type":"image","data":b64(&bytes),"mimeType":"image/png"})])
}

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

// ---------- copy and host path policy ----------

/// Roots a host path may live under: the machine's declared shared dirs and the plugin's state dir. Canonicalized.
fn allowed_roots(machine: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(doc) = hm::load_doc(&hm::manifest_path(&hm::repo_root()))
        && let Some(dirs) = doc.get("machines").and_then(|m| m.get(machine)).and_then(|m| m.get("dirs")).and_then(|d| d.as_map())
    {
        for (_, v) in dirs {
            let host = match (v.as_str(), v.get("host").or_else(|| v.get("path")).and_then(|n| n.as_str())) {
                (Some(s), _) | (None, Some(s)) => s,
                _ => continue,
            };
            roots.push(PathBuf::from(hm::expand_user(host)));
        }
    }
    if let Some(dir) = crate::root::root_file().parent() {
        roots.push(dir.to_path_buf());
    }
    roots.into_iter().filter_map(|r| std::fs::canonicalize(r).ok()).collect()
}

/// Resolve `host` (which must be absolute, free of `..`, and, after resolving symlinks, under an allowed root).
/// With `must_exist == false` the final component may be missing (copy_out target); its parent must exist.
fn checked_host_path(machine: &str, host: &str, must_exist: bool) -> Result<PathBuf, String> {
    let p = Path::new(host);
    if !p.is_absolute() {
        return Err("host_path must be absolute".into());
    }
    if p.components().any(|c| matches!(c, Component::ParentDir)) || host.contains('\0') {
        return Err("host_path must not contain '..'".into());
    }
    let resolved = match std::fs::canonicalize(p) {
        Ok(r) => r,
        Err(_) if !must_exist => {
            let parent = p.parent().ok_or("host_path has no parent")?;
            let file = p.file_name().ok_or("host_path has no file name")?;
            std::fs::canonicalize(parent).map_err(|e| format!("host directory unusable: {e}"))?.join(file)
        }
        Err(e) => return Err(format!("host_path unusable: {e}")),
    };
    let roots = allowed_roots(machine);
    if roots.iter().any(|r| resolved.starts_with(r)) {
        Ok(resolved)
    } else {
        Err("host_path is outside the machine's shared folder and the plugin state dir".into())
    }
}

fn tool_copy_in(a: &Value) -> Result<Vec<Value>, String> {
    let name = ident(a, "name")?;
    let host = checked_host_path(name, s_arg(a, "host_path")?, true)?;
    let guest = guest_path(a, "guest_path")?;
    let meta = std::fs::metadata(&host).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() as usize > COPY_CAP {
        return Err("host_path must be a regular file of at most 64 MB".into());
    }
    let data = std::fs::read(&host).map_err(|e| e.to_string())?;
    let n = data.len();
    let script = "mkdir -p \"$(dirname \"$1\")\" && cat > \"$1\"";
    let g = ["/bin/sh", "-c", script, "sh", &guest].map(String::from);
    let o = run_child(&exec_argv(name, &g), Some(data), Duration::from_secs(300), OUTPUT_CAP)?;
    if o.timed_out || o.rc != Some(0) {
        return Err(format!("copy failed (rc {:?}): {}", o.rc, lossy(&o.stderr).trim()));
    }
    Ok(vec![text(format!("copied {n} bytes to {guest}"))])
}

fn tool_copy_out(a: &Value) -> Result<Vec<Value>, String> {
    let name = ident(a, "name")?;
    let host = checked_host_path(name, s_arg(a, "host_path")?, false)?;
    let guest = guest_path(a, "guest_path")?;
    let g = ["cat", "--", &guest].map(String::from);
    let o = run_child(&exec_argv(name, &g), None, Duration::from_secs(300), COPY_CAP)?;
    if o.timed_out || o.rc != Some(0) {
        return Err(format!("copy failed (rc {:?}): {}", o.rc, lossy(&o.stderr).trim()));
    }
    if o.stdout_truncated {
        return Err("guest file is larger than 64 MB".into());
    }
    std::fs::write(&host, &o.stdout).map_err(|e| format!("cannot write host file: {e}"))?;
    Ok(vec![text(format!("copied {} bytes to {}", o.stdout.len(), host.display()))])
}
