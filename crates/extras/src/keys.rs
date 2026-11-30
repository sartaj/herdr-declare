//! The managed block at the end of herdr's config.toml. Content outside the markers is never
//! touched; the block is rendered from the manifest's `keys`.
use anyhow::{anyhow, bail, Context, Result};
use hd_manifest::{KeyBinding, Manifest};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const BEGIN: &str = "# >>> herdr-declare keys (managed by herdr-declare apply; edits inside are overwritten) >>>";
pub const END: &str = "# <<< herdr-declare keys <<<";

/// A plan line: mark is one of `+ ~ -`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanLine {
    pub mark: char,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeysOutcome {
    pub changed: bool,
    /// sha256 of the block (empty when there is none), for state.json `keys.sha`.
    pub sha: String,
    pub bindings: Vec<(String, String)>,
}

/// The real `~/.config/herdr/config.toml` (no overrides): what "the real config" means to callers that must not
/// reload herdr for a scratch copy.
pub fn default_config_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
    PathBuf::from(home).join(".config/herdr/config.toml")
}

/// The config.toml `apply` manages: `HERDR_DECLARE_HERDR_CONFIG`, else under `HERDR_DECLARE_HOME`, else the real one.
pub fn config_path() -> PathBuf {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    if let Some(p) = env("HERDR_DECLARE_HERDR_CONFIG") {
        return PathBuf::from(p);
    }
    match env("HERDR_DECLARE_HOME") {
        Some(h) => PathBuf::from(h).join(".config/herdr/config.toml"),
        None => default_config_path(),
    }
}

fn title_of(action: &str) -> String {
    format!("herdr-declare: {}", action.replace('-', " "))
}

/// The block text for these bindings (empty string for none). Ends with a newline.
pub fn render_block(keys: &[KeyBinding]) -> String {
    if keys.is_empty() {
        return String::new();
    }
    let mut s = format!("{BEGIN}\n");
    for k in keys {
        let desc = k.description.clone().unwrap_or_else(|| title_of(&k.action));
        s.push_str("[[keys.command]]\n");
        s.push_str(&format!("key = {}\n", quote(&k.key)));
        s.push_str("type = \"plugin_action\"\n");
        s.push_str(&format!("command = {}\n", quote(&format!("{}.{}", crate::PLUGIN_ID, k.action))));
        s.push_str(&format!("description = {}\n", quote(&desc)));
    }
    s.push_str(END);
    s.push('\n');
    s
}

fn quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// Split into (before, block, after) at the markers. `before` has the one blank separator line
/// we wrote ahead of the block removed.
fn split(text: &str) -> Result<(String, Option<String>, String)> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let b = lines.iter().position(|l| l.trim_end() == BEGIN);
    let Some(b) = b else {
        return Ok((text.to_string(), None, String::new()));
    };
    let e = lines[b..]
        .iter()
        .position(|l| l.trim_end() == END)
        .map(|p| p + b)
        .ok_or_else(|| anyhow!("keys: begin marker without end marker, nothing written"))?;
    let mut before: Vec<&str> = lines[..b].to_vec();
    if before.last().is_some_and(|l| l.trim().is_empty()) {
        before.pop();
    }
    Ok((before.concat(), Some(lines[b..=e].concat()), lines[e + 1..].concat()))
}

/// `(key, command)` pairs of the `[[keys.command]]` tables in a TOML text.
fn bindings_of(text: &str) -> Result<Vec<(String, String)>> {
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| anyhow!("config.toml does not parse: {e}"))?;
    let mut out = vec![];
    if let Some(arr) = doc.get("keys").and_then(|k| k.get("command")).and_then(|c| c.as_array_of_tables()) {
        for t in arr {
            if let Some(key) = t.get("key").and_then(|k| k.as_str()) {
                let cmd = t.get("command").and_then(|c| c.as_str()).unwrap_or("");
                out.push((key.to_string(), cmd.to_string()));
            }
        }
    }
    Ok(out)
}

fn action_of(cmd: &str) -> Option<&str> {
    cmd.strip_prefix(crate::PLUGIN_ID).and_then(|r| r.strip_prefix('.'))
}

/// What apply would change: `+ key <action> <key>`, `~ key <action> <old> -> <new>`, `- key <action> <key>`.
pub fn plan_keys(m: &Manifest, cfg: &Path) -> Result<Vec<PlanLine>> {
    let text = read_cfg(cfg)?;
    let (_, block, _) = split(&text)?;
    let have: Vec<(String, String)> = match &block {
        Some(b) => bindings_of(b)?.into_iter().filter_map(|(k, c)| action_of(&c).map(|a| (a.to_string(), k))).collect(),
        None => vec![],
    };
    let want = m.keys();
    let mut out = vec![];
    for w in &want {
        match have.iter().find(|(a, _)| a == &w.action) {
            None => out.push(PlanLine { mark: '+', text: format!("key {} {}", w.action, w.key) }),
            Some((_, old)) if old != &w.key => {
                out.push(PlanLine { mark: '~', text: format!("key {} {} -> {}", w.action, old, w.key) })
            }
            _ => {}
        }
    }
    for (a, k) in &have {
        if !want.iter().any(|w| &w.action == a) {
            out.push(PlanLine { mark: '-', text: format!("key {a} {k}") });
        }
    }
    Ok(out)
}

fn read_cfg(cfg: &Path) -> Result<String> {
    match std::fs::read_to_string(cfg) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", cfg.display())),
    }
}

/// Render the block into `cfg`. Refuses (nothing written) on a key already bound outside the
/// block or a result that does not parse. Writes tmp + rename only on change. Reloading herdr
/// is the caller's job (`reload_config`), and only for the real config.
pub fn apply_keys(m: &Manifest, cfg: &Path) -> Result<KeysOutcome> {
    let (_, new, out) = build(m, cfg)?;
    if out.changed {
        let tmp = cfg.with_extension(format!("toml.tmp{}", std::process::id()));
        std::fs::write(&tmp, &new).with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, cfg).with_context(|| format!("rename onto {}", cfg.display()))?;
    }
    Ok(out)
}

/// What `apply_keys` would do, including its refusals, without writing.
pub fn preview_keys(m: &Manifest, cfg: &Path) -> Result<KeysOutcome> {
    build(m, cfg).map(|(_, _, o)| o)
}

/// (old text, new text, outcome)
fn build(m: &Manifest, cfg: &Path) -> Result<(String, String, KeysOutcome)> {
    let want = m.keys();
    let text = read_cfg(cfg)?;
    let (before, _, after) = split(&text)?;
    let outside = format!("{before}{after}");
    for (k, _) in bindings_of(&outside)? {
        if want.iter().any(|w| w.key == k) {
            bail!("! keys: {k} is already bound outside the managed block, nothing written");
        }
    }
    let block = render_block(&want);
    let new = if block.is_empty() {
        outside.clone()
    } else {
        let mut s = before.clone();
        if !s.is_empty() {
            if !s.ends_with('\n') {
                s.push('\n');
            }
            s.push('\n');
        }
        s.push_str(&block);
        s.push_str(&after);
        s
    };
    // a bad result must never reach disk
    bindings_of(&new).map_err(|e| anyhow!("! keys: {e}, nothing written"))?;
    let sha = if block.is_empty() { String::new() } else { Sha256::digest(block.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>() };
    let bindings = want.iter().map(|w| (w.action.clone(), w.key.clone())).collect();
    let changed = new != text && !(text.is_empty() && new.is_empty());
    Ok((text, new, KeysOutcome { changed, sha, bindings }))
}
