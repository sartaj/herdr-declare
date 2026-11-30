//! Small helpers shared by the supervisor and declare ports: Python-compatible text handling, process
//! running, local time.
use chrono::{Local, TimeZone};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run a process: `(exit code, stdout)`. Mirrors `supervisor.default_runner`: stderr dropped, rc 1 when the
/// process cannot start or times out.
pub trait Runner {
    fn run(&self, argv: &[String], env: Option<&[(String, String)]>) -> (i32, String);
}

pub struct ProcRunner {
    pub timeout_secs: u64,
}

impl Default for ProcRunner {
    fn default() -> Self {
        ProcRunner { timeout_secs: 600 }
    }
}

impl Runner for ProcRunner {
    fn run(&self, argv: &[String], env: Option<&[(String, String)]>) -> (i32, String) {
        run_proc(argv, env, self.timeout_secs)
    }
}

pub fn run_proc(argv: &[String], env: Option<&[(String, String)]>, timeout_secs: u64) -> (i32, String) {
    use std::os::unix::process::CommandExt;
    let Some((prog, args)) = argv.split_first() else { return (1, String::new()) };
    let mut cmd = Command::new(prog);
    // own process group: a timeout kills the child and everything it left behind
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    for (k, v) in env.unwrap_or(&[]) {
        cmd.env(k, v);
    }
    let Ok(mut child) = cmd.spawn() else { return (1, String::new()) };
    let pgid = child.id() as i32;
    let kill_group = |child: &mut std::process::Child| {
        // SAFETY: killpg on the process group created above with process_group(0).
        unsafe { libc::killpg(pgid, libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    };
    let mut out = child.stdout.take();
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        let _ = tx.send(String::from_utf8_lossy(&b).into_owned());
    });
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    let rc = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) if Instant::now() >= deadline => {
                kill_group(&mut child);
                return (1, String::new());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return (1, String::new()),
        }
    };
    // a grandchild that keeps the pipe open must not hold us past the deadline
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(text) => (rc, text),
        Err(_) => {
            kill_group(&mut child);
            (1, String::new())
        }
    }
}

/// `print(line)` that never panics on a closed pipe.
pub fn outln(s: &str) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{s}");
}

pub fn gs<'v>(v: &'v Value, k: &str) -> Option<&'v str> {
    v.get(k).and_then(Value::as_str)
}

pub fn gi(v: &Value, k: &str) -> Option<i64> {
    v.get(k).and_then(Value::as_i64)
}

/// Python truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// `dict.get(k, default)` truthiness, the way `not s.get("enabled", True)` reads.
pub fn get_truthy(v: &Value, k: &str, default: bool) -> bool {
    v.get(k).map_or(default, truthy)
}

/// `str(value)` for the JSON shapes that appear in state.
pub fn pystr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        o => o.to_string(),
    }
}

/// `str.splitlines()`.
pub fn py_splitlines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars().peekable();
    let mut pending = false;
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push(std::mem::take(&mut cur));
                pending = false;
            }
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push(std::mem::take(&mut cur));
                pending = false;
            }
            c => {
                cur.push(c);
                pending = true;
            }
        }
    }
    if pending {
        out.push(cur);
    }
    out
}

/// `open(path, errors="replace").read()` with universal newlines. None when unreadable.
pub fn read_text(path: &str) -> Option<String> {
    let b = std::fs::read(path).ok()?;
    let s = String::from_utf8_lossy(&b).into_owned();
    Some(s.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `orchconf.read_marker`: stripped contents, None when unreadable.
pub fn read_marker(path: &str) -> Option<String> {
    let b = std::fs::read(path).ok()?;
    Some(String::from_utf8_lossy(&b).replace("\r\n", "\n").replace('\r', "\n").trim().to_string())
}

/// `orchconf.write_marker`.
pub fn write_marker(path: &str, text: &str) {
    if let Some(p) = Path::new(path).parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::write(path, format!("{text}\n"));
}

pub fn mtime(path: &str) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn local(ts: i64) -> chrono::DateTime<Local> {
    Local.timestamp_opt(ts, 0).single().unwrap_or_else(|| Local.timestamp_opt(0, 0).unwrap())
}

/// `datetime.fromtimestamp(ts).isoformat(timespec="seconds")`.
pub fn iso(ts: i64) -> String {
    local(ts).format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn expand_user(p: &str) -> String {
    hd_manifest::expand_user(p)
}

/// POSIX `cksum(1)` CRC.
pub fn posix_cksum(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = (i as u32) << 24;
        for _ in 0..8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04C1_1DB7 } else { c << 1 };
        }
        *slot = c;
    }
    let mut crc: u32 = 0;
    for &b in data {
        crc = (crc << 8) ^ table[(((crc >> 24) ^ b as u32) & 0xFF) as usize];
    }
    let mut n = data.len();
    while n != 0 {
        crc = (crc << 8) ^ table[(((crc >> 24) ^ (n as u32 & 0xFF)) & 0xFF) as usize];
        n >>= 8;
    }
    !crc
}

/// `json.dumps(str)` (ensure_ascii).
pub fn py_json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\x08' => o.push_str("\\b"),
            '\x0c' => o.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7f => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    o.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// `os.path.relpath(path, start)` (both made absolute and normalised lexically).
pub fn relpath(path: &Path, start: &Path) -> String {
    fn norm(p: &Path) -> Vec<String> {
        let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir().unwrap_or_default().join(p) };
        let mut out: Vec<String> = Vec::new();
        for c in abs.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(s) => out.push(s.to_string_lossy().into_owned()),
                _ => {}
            }
        }
        out
    }
    let (p, s) = (norm(path), norm(start));
    let common = p.iter().zip(&s).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".into(); s.len() - common];
    parts.extend(p[common..].iter().cloned());
    if parts.is_empty() { ".".into() } else { parts.join("/") }
}

/// `os.path.realpath`: symlinks resolved as far as the path exists.
pub fn realpath(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// `os.path.basename`.
pub fn basename(p: &str) -> String {
    p.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string()
}

/// A fancy-regex search the way `re.search` is used on manifest-supplied patterns.
pub fn re_search(pat: &str, text: &str, ignore_case: bool) -> bool {
    let p = if ignore_case { format!("(?i:{pat})") } else { pat.to_string() };
    fancy_regex::Regex::new(&p).ok().and_then(|r| r.is_match(text).ok()).unwrap_or(false)
}
