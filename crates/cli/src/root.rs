//! Which repo this run manages: `--root`, else `HERDR_DECLARE_ROOT`, else the first directory at or above the cwd
//! holding `.herdr-declared/.herdr-declare.yml`. Plugin entry points (`action`, `startup`) run from herdr with
//! whatever cwd it has, so they fall back to the root `herdr-declare up` recorded.
use crate::Cmd;
use hd_manifest as hm;
use std::path::PathBuf;
use std::process::ExitCode;

/// Where `up` remembers the managed repo for plugin entry points (`HERDR_DECLARE_CONFIG_DIR` overrides the dir).
pub fn root_file() -> PathBuf {
    let dir = std::env::var("HERDR_DECLARE_CONFIG_DIR").ok().filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/herdr-declare")
    });
    dir.join("root")
}

/// The managed repo `inbox install-hooks` recorded for `inbox` commands on this machine.
pub fn inbox_root_file() -> PathBuf {
    root_file().with_file_name("inbox-root")
}

/// The file written before the rename (`mail-root`): read as a fallback, cleaned up on `--remove`.
pub fn legacy_mail_root_file() -> PathBuf {
    root_file().with_file_name("mail-root")
}

/// The recorded inbox root: `inbox-root`, else the old `mail-root`.
fn recorded_inbox_root() -> Option<String> {
    std::fs::read_to_string(inbox_root_file()).or_else(|_| std::fs::read_to_string(legacy_mail_root_file())).ok()
}

fn needs_root(c: &Cmd) -> bool {
    match c {
        Cmd::Validate { path } => path.is_none(),
        Cmd::Schema { write } => *write,
        Cmd::Policy { kind: crate::PolicyKind::Detect { .. } } => false,
        Cmd::Up => false, // links the plugin; the root is only recorded when one is found
        _ => true,
    }
}

/// Pin the root for this process. Exit code 2 when a command needs one and there is none.
pub fn setup(root: Option<PathBuf>, cmd: &Cmd) -> Option<ExitCode> {
    if let Some(r) = root {
        let r = std::path::absolute(&r).unwrap_or(r);
        if !hm::manifest_path(&r).is_file() {
            eprintln!("herdr-declare: --root {}: no .herdr-declared/.herdr-declare.yml there", r.display());
            return Some(ExitCode::from(2));
        }
        hm::set_root(r);
        return None;
    }
    // `inbox` (or its alias `mail`) from an agent's worktree: the worktree's own manifest may be a stale branch copy
    // (or absent), so the root `inbox install-hooks` recorded for this machine wins over cwd discovery (HERDR_DECLARE_ROOT still wins).
    if matches!(cmd, Cmd::Inbox { .. })
        && std::env::var("HERDR_DECLARE_ROOT").map_or(true, |v| v.is_empty())
        && let Some(r) = recorded_inbox_root().map(|t| PathBuf::from(t.trim())).filter(|r| hm::manifest_path(r).is_file())
    {
        hm::set_root(r);
        return None;
    }
    if hm::discover_root().is_some() {
        return None;
    }
    let remembered = || std::fs::read_to_string(root_file()).ok().map(|t| PathBuf::from(t.trim())).filter(|r| hm::manifest_path(r).is_file());
    if matches!(cmd, Cmd::Action { .. } | Cmd::Startup | Cmd::Doctor | Cmd::Runner { .. })
        && let Some(r) = remembered()
    {
        hm::set_root(r);
        return None;
    }
    if needs_root(cmd) {
        eprintln!(
            "herdr-declare: no managed repo found. Pass --root <dir>, set HERDR_DECLARE_ROOT, or run inside a repo with .herdr-declared/.herdr-declare.yml"
        );
        return Some(ExitCode::from(2));
    }
    None
}
