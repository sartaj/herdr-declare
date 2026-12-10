//! Wiring for `hook`, `policy` and `approvals` (wave 2). The logic lives in the hd-policy crate.
use hd_manifest as hm;
use hd_policy as hp;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn code(n: i32) -> ExitCode {
    ExitCode::from(n as u8)
}

/// `hook permission|ask|observe --agent N`: always exit 0 (exit 2 would block a tool call).
pub fn hook(kind: hp::HookKind, agent: &str) -> ExitCode {
    code(hp::run_hook(kind, agent))
}

/// Runs before clap. Every hook invocation is parsed by hand and exits 0 with no output on any argument
/// error (a clap usage error is exit 2, which blocks a PreToolUse call). `policy hook-test <kind> --agent N`
/// is the scratch-harness entry: the only way to run a hook that honours the environment overrides.
/// `hook inbox --root <abs repo> [--agent <name>]`: anything malformed exits 0 (an exit 2 would wake the agent).
fn inbox_hook(rest: &[String]) -> ExitCode {
    let (mut agent, mut root) = (None, None);
    let mut it = rest.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--agent" => agent = it.next().cloned(),
            "--root" => root = it.next().map(PathBuf::from),
            _ => {}
        }
    }
    match root {
        Some(r) if r.is_absolute() && hm::manifest_path(&r).is_file() => hm::set_root(r),
        _ => return ExitCode::SUCCESS,
    }
    crate::inbox_cmd::hook(agent.filter(|a| !a.is_empty()))
}

pub fn hook_precheck() -> Option<ExitCode> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (rest, mut run) = match a.first().map(String::as_str) {
        Some("hook") => (&a[1..], hp::RunMode::Hook),
        Some("policy") if a.get(1).map(String::as_str) == Some("hook-test") => (&a[2..], hp::RunMode::Trusted),
        _ => return None,
    };
    if run == hp::RunMode::Hook && matches!(rest.first().map(String::as_str), Some("inbox" | "mail")) {
        return Some(inbox_hook(&rest[1..]));
    }
    let kind = match rest.first().map(String::as_str) {
        Some("permission") => hp::HookKind::Permission,
        Some("ask") => hp::HookKind::Ask,
        Some("observe") => hp::HookKind::Observe,
        _ => return Some(ExitCode::SUCCESS),
    };
    let mut agent: Option<String> = None;
    let mut root: Option<PathBuf> = None;
    let mut it = rest[1..].iter();
    while let Some(x) = it.next() {
        if x == "--agent" {
            agent = it.next().cloned();
        } else if let Some(v) = x.strip_prefix("--agent=") {
            agent = Some(v.to_string());
        } else if x == "--root" {
            root = it.next().map(PathBuf::from);
        } else if let Some(v) = x.strip_prefix("--root=") {
            root = Some(PathBuf::from(v));
        } else if x == "--shadow-child" && run == hp::RunMode::Hook {
            run = hp::RunMode::ShadowChild;
        }
    }
    // A rendered hook finds its repo only through the `--root` in its command (absolute; it ignores the environment
    // and the cwd, which is a worktree with a stale manifest). Without one it decides nothing. The scratch harness
    // (`hook-test`) may omit it and use HERDR_DECLARE_ROOT or the cwd.
    match root {
        Some(r) if r.is_absolute() => hm::set_root(r),
        Some(_) => return Some(ExitCode::SUCCESS),
        None if run != hp::RunMode::Trusted => return Some(ExitCode::SUCCESS),
        None => {}
    }
    match agent.filter(|a| !a.is_empty()) {
        Some(agent) => Some(code(hp::run_hook_as(kind, &agent, run))),
        None => Some(ExitCode::SUCCESS),
    }
}

pub fn approvals(dry: bool, agent: Option<String>, check: bool) -> ExitCode {
    code(hp::sweep(dry, agent.as_deref(), check))
}

fn read_lines(file: &Path) -> Result<Vec<String>, ExitCode> {
    std::fs::read_to_string(file).map(|t| hp::splitlines(&t)).map_err(|e| {
        eprintln!("policy: cannot read {}: {e}", file.display());
        ExitCode::from(1)
    })
}

/// `policy detect FILE`: the dialog as JSON (`null` when none), as `json.dumps(approver.detect(lines))`.
pub fn detect(file: &Path) -> ExitCode {
    let lines = match read_lines(file) {
        Ok(l) => l,
        Err(c) => return c,
    };
    let v = hp::detect(&lines).map(|d| d.to_json()).unwrap_or(serde_json::Value::Null);
    println!("{}", serde_json::to_string(&v).unwrap_or_default());
    ExitCode::SUCCESS
}

/// `policy decide --agent N --dialog FILE`: `[action, keys, label, reason]` from decide().
pub fn decide(agent: &str, file: &Path) -> ExitCode {
    let lines = match read_lines(file) {
        Ok(l) => l,
        Err(c) => return c,
    };
    let Some(d) = hp::detect(&lines) else {
        eprintln!("policy: no dialog recognised in {}", file.display());
        return ExitCode::from(1);
    };
    let cfg = match hm::load(None) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return ExitCode::from(2);
        }
    };
    let env = hp::Env::from_config(&cfg);
    let manifest = match hm::read_manifest(&env.config_path) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return ExitCode::from(2);
        }
    };
    let (skill, spec) = match hp::read_skill(&manifest) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("approver: invalid config: {e}");
            return ExitCode::from(2);
        }
    };
    let model = spec.get("model").and_then(|m| m.as_str()).unwrap_or("sonnet").to_string();
    let limits = hp::hard_limits(&env.root, agent);
    let (action, keys, label, reason) = hp::decide(&env, agent, &d, &skill, &model, limits.as_deref());
    println!("{}", serde_json::json!([action.as_str(), keys, label, reason]));
    ExitCode::SUCCESS
}

/// `policy render-hooks --agent N --worktree W [--bin B] [--shadow] [--remove]`; the root comes from `--root` or
/// discovery like every command.
pub fn render_hooks(agent: &str, worktree: &Path, bin: Option<PathBuf>, shadow: bool, remove: bool) -> ExitCode {
    let bin = bin.unwrap_or_else(|| std::env::current_exe().unwrap_or_default());
    let mode = if remove { hp::Mode::Off } else if shadow { hp::Mode::Shadow } else { hp::Mode::Live };
    match hp::render_hooks_mode(agent, worktree, &bin, &hm::repo_root(), mode) {
        Ok(c) => {
            println!("{:?} {}{}", c.kind, c.path.display(), c.sha.map(|s| format!(" sha={s}")).unwrap_or_default());
            if c.kind == hp::ChangeKind::InvalidJson {
                eprintln!("! hooks {agent}: settings.local.json is not valid JSON, left");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("policy: {e}");
            ExitCode::from(1)
        }
    }
}
