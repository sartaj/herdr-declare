use anyhow::{bail, Result};
use std::path::Path;

pub const PLUGIN_ID: &str = "herdr-declare";

/// Plugin pane entrypoint behind an action id.
pub fn action_entrypoint(action: &str) -> Option<&'static str> {
    Some(match action {
        "plan" => "plan",
        "open-world" => "world-picker",
        "queue" => "queue",
        "talk" => "talk",
        "ask-here" => "ask-here",
        _ => return None,
    })
}

/// Shape check of a herdr-plugin.toml against what herdr documents (and the installed example
/// manifests use): id, name, version, min_herdr_version; unique action and pane ids;
/// a command array on every action, pane, build and startup entry; known placements.
pub fn check_plugin_toml(path: &Path) -> Result<()> {
    let text = std::fs::read_to_string(path)?;
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    for k in ["id", "name", "version", "min_herdr_version"] {
        if doc.get(k).and_then(|v| v.as_str()).is_none_or(str::is_empty) {
            bail!("{}: missing `{k}`", path.display());
        }
    }
    let mut seen = std::collections::HashSet::new();
    for table in ["build", "startup", "actions", "panes"] {
        let Some(arr) = doc.get(table).and_then(|t| t.as_array_of_tables()) else { continue };
        for t in arr {
            if t.get("command").and_then(|c| c.as_array()).is_none_or(|a| a.is_empty()) {
                bail!("{table}: entry without a non-empty `command` array");
            }
            if matches!(table, "actions" | "panes") {
                let id = t.get("id").and_then(|v| v.as_str()).unwrap_or_default();
                if id.is_empty() || !seen.insert(format!("{table}:{id}")) {
                    bail!("{table}: missing or duplicate id `{id}`");
                }
            }
            if table == "panes" {
                let p = t.get("placement").and_then(|v| v.as_str()).unwrap_or_default();
                if !["split", "popup", "overlay", "tab"].contains(&p) {
                    bail!("panes: unknown placement `{p}`");
                }
            }
        }
    }
    Ok(())
}

// ---- linking the plugin into herdr (plan/apply plugin step, `up`, `doctor`) ----------------------------------------

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The herdr CLI: `HERDR_DECLARE_HERDR`, else `herdr` on PATH.
pub fn herdr_bin() -> String {
    std::env::var("HERDR_DECLARE_HERDR").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "herdr".into())
}

/// The plugin repo to link: `HERDR_DECLARE_PLUGIN_DIR`; else the repo this binary was built in
/// (`<repo>/target/{release,debug}/herdr-declare`); else the manifest's `plugin.path` (relative to the managed repo).
pub fn plugin_repo(declared: Option<&str>, root: &Path) -> Option<PathBuf> {
    let has_toml = |d: &Path| d.join("herdr-plugin.toml").is_file();
    if let Some(d) = std::env::var("HERDR_DECLARE_PLUGIN_DIR").ok().filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    if let Some(d) = exe.as_deref().and_then(|e| e.ancestors().nth(3)).filter(|d| has_toml(d)) {
        return Some(d.to_path_buf());
    }
    let d = root.join(declared?);
    has_toml(&d).then_some(d)
}

/// Run a command with a deadline; (exit code, stdout). Stderr is merged into the returned text on failure.
fn run_cli(prog: &str, args: &[&str], cwd: Option<&Path>, secs: u64) -> Result<(i32, String), String> {
    let mut c = Command::new(prog);
    c.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let mut child = c.spawn().map_err(|e| format!("{prog}: {e}"))?;
    let (mut o, mut e) = (child.stdout.take(), child.stderr.take());
    let ho = std::thread::spawn(move || {
        let mut b = String::new();
        if let Some(o) = o.as_mut() {
            let _ = std::io::Read::read_to_string(o, &mut b);
        }
        b
    });
    let he = std::thread::spawn(move || {
        let mut b = String::new();
        if let Some(e) = e.as_mut() {
            let _ = std::io::Read::read_to_string(e, &mut b);
        }
        b
    });
    let t0 = Instant::now();
    let code = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s.code().unwrap_or(1),
            Ok(None) if t0.elapsed() > Duration::from_secs(secs) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{prog} {}: timed out", args.join(" ")));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let (out, err) = (ho.join().unwrap_or_default(), he.join().unwrap_or_default());
    Ok((code, if code == 0 { out } else { format!("{out}{err}") }))
}

/// Where herdr has the plugin linked.
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    Missing,
    At(PathBuf),
}

/// `herdr plugin list --json`: the entry for `id` (tolerates a bare array or `{"plugins": [..]}`).
pub fn link_of(herdr: &str, id: &str) -> Result<Link, String> {
    let (rc, out) = run_cli(herdr, &["plugin", "list", "--json"], None, 20)?;
    if rc != 0 {
        return Err(format!("herdr plugin list failed: {}", out.trim()));
    }
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| format!("herdr plugin list: not JSON: {e}"))?;
    let items = v.get("plugins").and_then(|p| p.as_array()).or_else(|| v.as_array()).ok_or("herdr plugin list: unexpected shape")?;
    for it in items {
        let got = it.get("plugin_id").or_else(|| it.get("id")).and_then(|x| x.as_str());
        if got == Some(id) {
            let root = it
                .get("plugin_root")
                .and_then(|x| x.as_str())
                .map(PathBuf::from)
                .or_else(|| it.get("manifest_path").and_then(|x| x.as_str()).and_then(|p| Path::new(p).parent().map(Path::to_path_buf)));
            return Ok(root.map_or(Link::Missing, Link::At));
        }
    }
    Ok(Link::Missing)
}

/// Same directory (symlinks resolved when the path exists).
pub fn same_dir(a: &Path, b: &Path) -> bool {
    a.canonicalize().unwrap_or_else(|_| a.to_path_buf()) == b.canonicalize().unwrap_or_else(|_| b.to_path_buf())
}

/// `herdr plugin link <repo>`, after `plugin unlink <id>` when it is linked somewhere else.
pub fn link(herdr: &str, id: &str, repo: &Path, relink: bool) -> Result<(), String> {
    if relink {
        let (rc, out) = run_cli(herdr, &["plugin", "unlink", id], None, 20)?;
        if rc != 0 {
            return Err(format!("herdr plugin unlink failed: {}", out.trim()));
        }
    }
    let p = repo.to_string_lossy();
    let (rc, out) = run_cli(herdr, &["plugin", "link", &p], None, 20)?;
    if rc != 0 {
        return Err(format!("herdr plugin link failed: {}", out.trim()));
    }
    Ok(())
}

/// Run the `[[build]]` commands of herdr-plugin.toml for macOS in the plugin repo (what herdr does on install, and
/// what `plugin link` skips).
pub fn run_build(repo: &Path) -> Result<(), String> {
    let path = repo.join("herdr-plugin.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("{}: {e}", path.display()))?;
    let Some(builds) = doc.get("build").and_then(|b| b.as_array_of_tables()) else { return Ok(()) };
    for b in builds {
        let on_mac = b.get("platforms").and_then(|p| p.as_array()).is_none_or(|a| a.iter().any(|x| x.as_str() == Some("macos")));
        let Some(cmd) = b.get("command").and_then(|c| c.as_array()) else { continue };
        let argv: Vec<&str> = cmd.iter().filter_map(|x| x.as_str()).collect();
        if !on_mac || argv.is_empty() {
            continue;
        }
        let st = Command::new(argv[0]).args(&argv[1..]).current_dir(repo).status().map_err(|e| format!("{}: {e}", argv[0]))?;
        if !st.success() {
            return Err(format!("build failed ({}): {}", st.code().map_or("signal".into(), |c| c.to_string()), argv.join(" ")));
        }
    }
    Ok(())
}

/// First `x.y.z` in a version line (`herdr 0.9.5`).
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let tok = s.split_whitespace().find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut it = tok.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

pub struct Check {
    pub ok: bool,
    pub name: &'static str,
    pub detail: String,
}

/// `doctor`: the plugin link, `herdr --version >= min_herdr_version`, and cargo.
pub fn doctor(repo: Option<&Path>, min_version: Option<&str>, home: &str) -> Vec<Check> {
    let herdr = herdr_bin();
    let mut out = vec![];
    let link = match (repo, link_of(&herdr, PLUGIN_ID)) {
        (_, Err(e)) => Check { ok: false, name: "plugin link", detail: e },
        (None, Ok(_)) => Check { ok: false, name: "plugin link", detail: "no plugin repo found (set HERDR_DECLARE_PLUGIN_DIR)".into() },
        (Some(_), Ok(Link::Missing)) => Check { ok: false, name: "plugin link", detail: "not linked: run herdr-declare up".into() },
        (Some(r), Ok(Link::At(p))) if same_dir(&p, r) => Check { ok: true, name: "plugin link", detail: format!("linked at {}", p.display()) },
        (Some(r), Ok(Link::At(p))) => Check {
            ok: false,
            name: "plugin link",
            detail: format!("linked at {} but this build is {}: run herdr-declare up", p.display(), r.display()),
        },
    };
    out.push(link);
    let min = min_version.and_then(parse_version);
    out.push(match run_cli(&herdr, &["--version"], None, 10) {
        Err(e) => Check { ok: false, name: "herdr version", detail: e },
        Ok((_, text)) => match (parse_version(&text), min) {
            (Some(v), Some(m)) if v < m => Check { ok: false, name: "herdr version", detail: format!("{} is older than min_herdr_version {}", text.trim(), min_version.unwrap_or("")) },
            (Some(_), _) => Check { ok: true, name: "herdr version", detail: text.trim().to_string() },
            (None, _) => Check { ok: false, name: "herdr version", detail: format!("cannot read a version from {:?}", text.trim()) },
        },
    });
    let cargo = PathBuf::from(home).join(".cargo/bin/cargo");
    out.push(if cargo.is_file() {
        Check { ok: true, name: "cargo", detail: cargo.display().to_string() }
    } else {
        Check { ok: false, name: "cargo", detail: format!("{} not found", cargo.display()) }
    });
    out
}
