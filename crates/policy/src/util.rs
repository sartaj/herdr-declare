//! Small helpers that mirror the Python in approver.py (character slices, `str.splitlines`, one_line).
use serde_json::Value;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// `re.sub(r"\s+", " ", s).strip()[:n]`
pub fn one_line(s: &str, n: usize) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(n).collect()
}

/// `s[:n]` counted in characters.
pub fn head(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `re.sub(r"[^a-z0-9]+", " ", s.lower()).strip()`
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in s.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if gap && !out.is_empty() {
                out.push(' ');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// Python `str.splitlines()`.
pub fn splitlines(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\r' => {
                if it.peek() == Some(&'\n') {
                    it.next();
                }
                out.push(std::mem::take(&mut cur));
            }
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn sha1_hex(s: &str) -> String {
    hex(&Sha1::digest(s.as_bytes()))
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Python `str(x)`: a string as is, anything else as its repr.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => hd_manifest::py_repr(other),
    }
}

/// Canonical JSON: keys sorted at every level, no spaces. What the audit digest hashes.
pub fn canonical(v: &Value) -> String {
    fn go(v: &Value, out: &mut String) {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::to_string(k).unwrap_or_default());
                    out.push(':');
                    go(&m[*k], out);
                }
                out.push('}');
            }
            Value::Array(a) => {
                out.push('[');
                for (i, x) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    go(x, out);
                }
                out.push(']');
            }
            other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
        }
    }
    let mut s = String::new();
    go(v, &mut s);
    s
}

/// `json.dumps(obj)` default spacing (`", "` and `": "`), keys in the given order. Strings as UTF-8.
pub fn py_dumps(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let parts: Vec<String> =
                m.iter().map(|(k, x)| format!("{}: {}", serde_json::to_string(k).unwrap_or_default(), py_dumps(x))).collect();
            format!("{{{}}}", parts.join(", "))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(py_dumps).collect::<Vec<_>>().join(", ")),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// `PATH` as approver.main extends it.
pub fn extended_path() -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    let cur = std::env::var("PATH").unwrap_or_default();
    format!("{cur}:{home}/homebrew/bin:{home}/.local/bin:/usr/bin:/bin:/usr/sbin:/sbin:/usr/local/bin")
}

/// `approver.run`: `(rc, stdout, stderr)`; a spawn failure or a timeout is `(1, "", "run failed")`.
pub fn run_cmd(argv: &[String], timeout: Duration, stdin: Option<&str>, cwd: Option<&Path>) -> (i32, String, String) {
    use std::os::unix::process::CommandExt;
    let fail = || (1, String::new(), "run failed".to_string());
    let Some((prog, args)) = argv.split_first() else { return fail() };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .env("PATH", extended_path())
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let Ok(mut child) = cmd.spawn() else { return fail() };
    if let (Some(text), Some(mut si)) = (stdin, child.stdin.take()) {
        let text = text.as_bytes().to_vec();
        std::thread::spawn(move || {
            let _ = si.write_all(&text);
        });
    }
    let mut so = child.stdout.take();
    let mut se = child.stderr.take();
    let t_out = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = so.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let t_err = std::thread::spawn(move || {
        let mut b = Vec::new();
        if let Some(o) = se.as_mut() {
            let _ = o.read_to_end(&mut b);
        }
        b
    });
    let deadline = Instant::now() + timeout;
    let rc = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(-1),
            Ok(None) if Instant::now() >= deadline => {
                // SAFETY: killpg on the process group we created with process_group(0).
                unsafe {
                    libc::killpg(child.id() as i32, libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                return fail();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return fail(),
        }
    };
    // a grandchild that keeps the pipes open must not hang us: give the readers a short grace, then kill the group
    let grace = Instant::now() + Duration::from_secs(2);
    while !(t_out.is_finished() && t_err.is_finished()) && Instant::now() < grace {
        std::thread::sleep(Duration::from_millis(10));
    }
    if !(t_out.is_finished() && t_err.is_finished()) {
        // SAFETY: killpg on the process group we created with process_group(0).
        unsafe {
            libc::killpg(child.id() as i32, libc::SIGKILL);
        }
        std::thread::sleep(Duration::from_millis(100));
        if !(t_out.is_finished() && t_err.is_finished()) {
            return fail();
        }
    }
    let out = t_out.join().unwrap_or_default();
    let err = t_err.join().unwrap_or_default();
    (rc, String::from_utf8_lossy(&out).into_owned(), String::from_utf8_lossy(&err).into_owned())
}

static SECRET_PATTERNS: std::sync::LazyLock<Vec<(regex::Regex, &'static str)>> = std::sync::LazyLock::new(|| {
    let r = |p: &str, to: &'static str| (regex::Regex::new(p).expect("pattern"), to);
    vec![
        r(r"(?i)\bfly(ctl)?\b[^\n]*\bsecrets\b.*", "fly secrets <redacted>"),
        r(r#"(?i)"[^"\n]*(key|token|secret|passw|credential|auth)[^"\n]*"\s*:\s*"[^"]*""#, "\"<name>\": \"<redacted>\""),
        r(r#"(?i)\b([A-Za-z0-9_.-]*(key|token|secret|passw|passwd|credential|auth)[A-Za-z0-9_.-]*)\s*=\s*("[^"]*"|'[^']*'|\S+)"#, "$1=<redacted>"),
        r(r"(?i)(--?[a-z-]*(password|passwd|token|secret|api-?key|auth)[a-z-]*)[ =]\S+", "$1 <redacted>"),
        r(r"(?i)\b(bearer|basic|token)\s+[A-Za-z0-9._~+/=-]{8,}", "$1 <redacted>"),
        r(r"(?i)\bauthorization\s*:\s*\S+(\s+\S+)?", "authorization: <redacted>"),
        r(r"\b(sk|pk|rk|ghp|gho|ghs|ghu|github_pat|xox[a-z]|xapp|AKIA|ASIA|AIza|ya29)[-_A-Za-z0-9]{8,}", "<redacted>"),
        r(r"[A-Za-z0-9+/_=-]{32,}", "<redacted>"),
        r(r"\b[0-9a-fA-F]{24,}\b", "<redacted>"),
    ]
});

/// Redact secrets before text goes to a ledger title or a text message.
pub fn redact(s: &str) -> String {
    let mut out = s.to_string();
    for (re, to) in SECRET_PATTERNS.iter() {
        out = re.replace_all(&out, *to).into_owned();
    }
    out
}
