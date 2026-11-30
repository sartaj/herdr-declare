//! `plan`, `apply` and `supervisor`: the thin shells around hd-plan (declare.py and supervisor.py `main`).
use hd_herdr::Client;
use hd_manifest as hm;
use hd_plan::{lock_apply, Declare, Supervisor};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn env_path(k: &str) -> Option<PathBuf> {
    std::env::var(k).ok().filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn set_path(prepend_current: bool) {
    let home = std::env::var("HOME").unwrap_or_default();
    let extra = [format!("{home}/homebrew/bin"), format!("{home}/.local/bin")]
        .into_iter()
        .chain(["/usr/bin", "/bin", "/usr/sbin", "/sbin", "/usr/local/bin"].map(String::from))
        .collect::<Vec<_>>()
        .join(":");
    // Same PATH the supervisor always set for itself. For plan and apply it is appended, so a stub earlier on
    // PATH still wins.
    let path = if prepend_current {
        format!("{}:{extra}", std::env::var("PATH").unwrap_or_default())
    } else {
        extra
    };
    // SAFETY: called first thing in main, before any thread exists.
    unsafe { std::env::set_var("PATH", path) };
}

/// `declare.py plan|apply`.
pub fn declare(
    apply: bool,
    config: Option<PathBuf>,
    state: Option<PathBuf>,
    git_repo: Option<PathBuf>,
    yes: bool,
) -> ExitCode {
    set_path(true);
    let state = state.or_else(|| env_path("ORCH_DECLARE_STATE"));
    let git_repo = git_repo.or_else(|| env_path("ORCH_GIT_REPO"));
    if apply && git_repo.is_some() {
        eprintln!("declare: --git-repo is for plan only (apply writes to the manifest's own repo)");
        return ExitCode::from(2);
    }
    let p = hm::config_path(config.as_deref());
    let loaded = hm::read_manifest(&p).and_then(|m| hm::load(Some(&p)).map(|c| (m, c)));
    let (manifest, cfg) = match loaded {
        Ok(x) => x,
        Err(e) => {
            eprintln!("declare: invalid manifest, nothing deleted:\n{e}");
            return ExitCode::from(1);
        }
    };
    let root = cfg.raw["_repo_root"].as_str().unwrap_or("").to_string();
    let state_path = state.unwrap_or_else(|| Path::new(&root).join(hm::DECLARED_DIR).join("state.json"));
    let mut d = Declare::new(
        &cfg.raw,
        &manifest,
        state_path.clone(),
        apply,
        yes,
        git_repo.map(|p| p.to_string_lossy().into_owned()),
        Client::new(),
    );
    let _lock = if apply {
        match lock_apply(&state_path) {
            Ok(Some(f)) => Some(f),
            Ok(None) => {
                println!("declare: another apply is running, skipped");
                return ExitCode::SUCCESS;
            }
            Err(e) => {
                eprintln!("declare: cannot take the apply lock for {}: {e}", state_path.display());
                return ExitCode::from(1);
            }
        }
    } else {
        None
    };
    ExitCode::from(d.execute() as u8)
}

/// `supervisor.py [--dry]`.
pub fn supervisor(dry: bool, config: Option<PathBuf>) -> ExitCode {
    set_path(false);
    let cfg = match hm::load(config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("supervisor: invalid config: {e}");
            return ExitCode::from(1);
        }
    };
    let has_rules = cfg.raw["rule"].as_array().is_some_and(|r| !r.is_empty());
    if cfg.raw.get("supervisor").is_none() || !has_rules {
        eprintln!("supervisor: config needs the keepalive section and its rules");
        return ExitCode::from(1);
    }
    let mut sup = Supervisor::new(&cfg.raw, Client::new(), dry);
    guard_renames(&mut sup, &cfg.raw, config.as_deref());
    sup.run_all();
    ExitCode::SUCCESS
}

/// A rename that is declared (manifest `renamed_from`) or pending (state.json `rename_pending`) must not make the
/// supervisor start a second session under the new name. Best effort: an unreadable manifest or state adds nothing
/// (the config already loaded, and a missing state.json means no rename ever started).
fn guard_renames(sup: &mut Supervisor, raw: &serde_json::Value, config: Option<&Path>) {
    if let Ok(m) = hm::read_manifest(&hm::config_path(config)) {
        for a in m.agents() {
            if !a.renamed_from.is_empty() {
                sup.renamed_from.insert(a.name.clone(), a.renamed_from.clone());
            }
        }
    }
    let root = raw["_repo_root"].as_str().unwrap_or("");
    let path = env_path("ORCH_DECLARE_STATE").unwrap_or_else(|| Path::new(root).join(hm::DECLARED_DIR).join("state.json"));
    if let Ok(Some(st)) = hd_plan::load_state(&path) {
        for rec in st.agents().values() {
            if let Some(to) = rec.get("rename_pending").and_then(|p| p.get("to")).and_then(|t| t.as_str()) {
                sup.skip.insert(to.to_string());
            }
        }
    }
}
