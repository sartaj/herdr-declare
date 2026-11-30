//! Rendering our hook entries into `<worktree>/.claude/settings.local.json` (contract 7.7). Only hook objects
//! whose command is `<path>/herdr-declare hook <kind> --agent <n> [--root <repo>]` are ours; every other hook object
//! (even one sharing our matcher group), every other key and their order are kept.
use crate::util::sha256_hex;
use hd_manifest::Mode;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeKind {
    /// Nothing to do (already as wanted, or nothing of ours to remove).
    Unchanged,
    Added,
    Updated,
    Removed,
    /// The file is not valid JSON (or not an object, or `hooks` has an unexpected shape): left alone.
    InvalidJson,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: PathBuf,
    /// sha256 of the entries we render (None when removed).
    pub sha: Option<String>,
}

fn quote(p: &str) -> String {
    if p.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+@:".contains(c)) {
        p.to_string()
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

/// The rendered command carries `--root <absolute repo>`: a hook ignores environment overrides, and the binary lives
/// in its own plugin repo, so the managed repo cannot be found from the executable or (in a worktree) the cwd.
fn entry(matcher: &str, bin: &str, sub: &str, agent: &str, root: &str) -> Value {
    json!({"matcher": matcher, "hooks": [{"type": "command", "timeout": 120,
        "command": format!("{} hook {sub} --agent {} --root {}", quote(bin), quote(agent), quote(root))}]})
}

/// The groups we want, per event.
fn wanted(agent: &str, bin: &Path, root: &Path, mode: Mode) -> Vec<(&'static str, Value)> {
    let b = bin.to_string_lossy();
    let r = root.to_string_lossy();
    let mut v = vec![
        ("PermissionRequest", entry("*", &b, "permission", agent, &r)),
        ("PreToolUse", entry("AskUserQuestion", &b, "ask", agent, &r)),
    ];
    if mode == Mode::Shadow {
        v.push(("PostToolUse", entry("*", &b, "observe", agent, &r)));
    }
    v
}

/// Minimal POSIX word split (single and double quotes, backslash); an unterminated quote gives no words.
fn shell_words(s: &str) -> Vec<String> {
    let (mut out, mut cur, mut has) = (Vec::new(), String::new(), false);
    let mut it = s.chars();
    while let Some(c) = it.next() {
        match c {
            ' ' | '\t' => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            '\'' => {
                has = true;
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(x) => cur.push(x),
                        None => return vec![],
                    }
                }
            }
            '"' => {
                has = true;
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some('\\') => match it.next() {
                            Some(x) => cur.push(x),
                            None => return vec![],
                        },
                        Some(x) => cur.push(x),
                        None => return vec![],
                    }
                }
            }
            '\\' => match it.next() {
                Some(x) => {
                    has = true;
                    cur.push(x)
                }
                None => return vec![],
            },
            x => {
                has = true;
                cur.push(x);
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// Our hook object: `<path>/herdr-declare hook <kind> --agent <agent>`, optionally followed by `--root <repo>` (the
/// older form without it is still ours, so a re-render replaces it).
fn hook_is_ours(h: &Value, agent: &str) -> bool {
    let Some(cmd) = h.get("command").and_then(|c| c.as_str()) else { return false };
    let w = shell_words(cmd);
    (w.len() == 5 || (w.len() == 7 && w[5] == "--root"))
        && Path::new(&w[0]).file_name().is_some_and(|f| f == "herdr-declare")
        && w[1] == "hook"
        && matches!(w[2].as_str(), "permission" | "ask" | "observe")
        && w[3] == "--agent"
        && w[4] == agent
}

fn group_has_ours(g: &Value, agent: &str) -> bool {
    g.get("hooks").and_then(|h| h.as_array()).is_some_and(|hs| hs.iter().any(|h| hook_is_ours(h, agent)))
}

/// Remove only our hook objects from a group. True when that left the group empty (so it should go).
fn strip_ours(g: &mut Value, agent: &str) -> bool {
    let Some(hs) = g.get_mut("hooks").and_then(|h| h.as_array_mut()) else { return false };
    let before = hs.len();
    hs.retain(|h| !hook_is_ours(h, agent));
    hs.is_empty() && before > 0
}

/// An exclusive lock on `<settings dir>/.herdr-declare.lock`, so two writers sharing a worktree cannot interleave.
struct Lock(std::fs::File);

impl Lock {
    fn take(dir: &Path) -> Result<Lock, String> {
        use std::os::unix::io::AsRawFd;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(".herdr-declare.lock"))
            .map_err(|e| e.to_string())?;
        let t0 = std::time::Instant::now();
        loop {
            // SAFETY: flock on a descriptor we own.
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Ok(Lock(f));
            }
            if t0.elapsed() > std::time::Duration::from_secs(10) {
                return Err("settings.local.json is locked by another writer".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: releasing the lock we hold.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// Frozen signature: permission and ask entries (no observe).
pub fn render_hooks(agent: &str, worktree: &Path, bin: &Path, root: &Path, want: bool) -> Result<Change, String> {
    render_hooks_mode(agent, worktree, bin, root, if want { Mode::Live } else { Mode::Off })
}

/// `mode` Live: permission + ask; Shadow: those plus observe; Off: remove ours.
pub fn render_hooks_mode(agent: &str, worktree: &Path, bin: &Path, repo: &Path, mode: Mode) -> Result<Change, String> {
    render_inner(agent, worktree, bin, repo, mode, true)
}

/// What `render_hooks_mode` would do, without creating, locking or writing anything (the `plan` side).
pub fn plan_hooks_mode(agent: &str, worktree: &Path, bin: &Path, repo: &Path, mode: Mode) -> Result<Change, String> {
    render_inner(agent, worktree, bin, repo, mode, false)
}

fn render_inner(agent: &str, worktree: &Path, bin: &Path, repo: &Path, mode: Mode, write: bool) -> Result<Change, String> {
    let dir = worktree.join(".claude");
    let path = dir.join("settings.local.json");
    let want = mode != Mode::Off;
    // nothing to remove from a file or directory that does not exist: do not create them
    if !want && !path.exists() {
        return Ok(Change { kind: ChangeKind::Unchanged, path, sha: None });
    }
    let _lock = if write { Some(Lock::take(&dir)?) } else { None };
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let mut root: Value = match &existing {
        None => Value::Object(Map::new()),
        Some(t) => match serde_json::from_str::<Value>(t) {
            Ok(v @ Value::Object(_)) => v,
            _ => return Ok(Change { kind: ChangeKind::InvalidJson, path, sha: None }),
        },
    };
    let invalid = |path: PathBuf| Ok(Change { kind: ChangeKind::InvalidJson, path, sha: None });
    let before = serde_json::to_string(&root).unwrap_or_default();
    let events = ["PermissionRequest", "PreToolUse", "PostToolUse"];
    // shapes we do not understand are left alone, never replaced
    if let Some(h) = root.get("hooks") {
        let Some(hm) = h.as_object() else { return invalid(path) };
        if events.iter().any(|ev| hm.get(*ev).is_some_and(|a| !a.is_array())) {
            return invalid(path);
        }
    }
    let had_ours = events.iter().any(|ev| {
        root.get("hooks").and_then(|h| h.get(*ev)).and_then(|a| a.as_array()).is_some_and(|a| a.iter().any(|g| group_has_ours(g, agent)))
    });
    let want_entries = if want { wanted(agent, bin, repo, mode) } else { vec![] };
    let sha = want.then(|| {
        let all: Vec<&Value> = want_entries.iter().map(|(_, v)| v).collect();
        sha256_hex(crate::util::canonical(&json!(all)).as_bytes())
    });
    let obj = root.as_object_mut().ok_or("settings.local.json is not an object")?;
    for ev in events {
        let desired = want_entries.iter().find(|(e, _)| *e == ev).map(|(_, v)| v.clone());
        if desired.is_none() && !obj.get("hooks").and_then(|h| h.get(ev)).is_some() {
            continue;
        }
        let hooks = obj.entry("hooks").or_insert_with(|| Value::Object(Map::new()));
        let Some(hm) = hooks.as_object_mut() else { return invalid(path) };
        match (hm.get_mut(ev).and_then(|a| a.as_array_mut()), desired) {
            (Some(arr), Some(d)) => {
                let ours: Vec<usize> = (0..arr.len()).filter(|i| group_has_ours(&arr[*i], agent)).collect();
                if ours.len() == 1 && arr[ours[0]] == d {
                    continue;
                }
                arr.retain_mut(|g| !strip_ours(g, agent));
                arr.push(d);
            }
            (Some(arr), None) => {
                // drop only the groups that our removal emptied (an empty group we did not touch stays)
                arr.retain_mut(|g| !strip_ours(g, agent));
                if arr.is_empty() {
                    hm.shift_remove(ev);
                }
            }
            (None, Some(d)) => {
                hm.insert(ev.into(), Value::Array(vec![d]));
            }
            (None, None) => {}
        }
    }
    // an empty `hooks` we may have created or emptied goes away
    if obj.get("hooks").and_then(|h| h.as_object()).is_some_and(|h| h.is_empty()) {
        obj.shift_remove("hooks");
    }
    let after = serde_json::to_string(&root).unwrap_or_default();
    if after == before && !(existing.is_none() && want) {
        return Ok(Change { kind: ChangeKind::Unchanged, path, sha });
    }
    let mut text = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    text.push('\n');
    if write {
        write_atomic(&dir, &path, text.as_bytes())?;
    }
    let kind = if !want {
        ChangeKind::Removed
    } else if had_ours {
        ChangeKind::Updated
    } else {
        ChangeKind::Added
    };
    Ok(Change { kind, path, sha })
}

/// Temp file in the same directory, fsync, mode of the existing file (else 0644), rename over.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o7777).unwrap_or(0o644);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!(".settings.local.json.tmp{}-{nanos}", std::process::id()));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}
