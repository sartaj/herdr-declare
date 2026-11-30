//! Claude Code hooks: `hook permission` (PermissionRequest), `hook ask` (PreToolUse on AskUserQuestion)
//! and `hook observe` (PostToolUse, shadow only). Contract section 7.
//!
//! Order inside a call: parse stdin, load config, policy lookup (`hooks: off` stops here), identity check,
//! tier 2 code guards (they never reach the model), tier 0 rules (no model), then the model (D1).
//! "No decision" prints nothing. Nothing here returns `updatedPermissions` or exit code 2.
use crate::dialog::{digest, Dialog, DANGER_RE, FORBIDDEN_OPTION_RE};
use crate::env::{append_line, Env};
use crate::escalate::escalate_hook;
use crate::model::{decide_with, hard_limits, model_timeout, Action};
use crate::screen::read_skill;
use crate::shellguard::{analyze, protected_rule, resolve_path, under_cwd, Analysis};
use crate::util::{canonical, head, one_line, redact, sha256_hex};
use hd_herdr::Client;
use hd_manifest as hm;
use hm::{ApprovalPolicy, Mode};
use regex::Regex;
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const ASK_DEADLINE: Duration = Duration::from_secs(100);
const STDIN_CAP: u64 = 1 << 20;
/// Hard stop of a hook process (Claude Code's default hook timeout is 120 s).
const WATCHDOG: Duration = Duration::from_secs(110);

static MONEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(stripe|paypal|venmo|wire transfer|credit card)\b").expect("pattern"));
/// Words that make a chosen AskUserQuestion option a tier 2 action (the option is prose, not a command).
static ASK_RISK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(push|merge|deploy\w*|publish\w*|release|delete|drop|destroy|wipe|erase|force|overwrite|production|prod|migrat\w*|send|email|text|message|pay|payment|purchase|buy|wire|sudo|install|rm)\b")
        .expect("pattern")
});
static SHELL_META_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[;&|`><\n\r]|\$\(").expect("pattern"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Routine,
    Review,
    Owner,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Allow { reason: String },
    Deny { message: String },
    NoDecision { reason: String },
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Verdict::Allow { .. } => "allow",
            Verdict::Deny { .. } => "deny",
            Verdict::NoDecision { .. } => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookKind {
    Permission,
    Ask,
    Observe,
}

impl HookKind {
    pub fn name(self) -> &'static str {
        match self {
            HookKind::Permission => "permission",
            HookKind::Ask => "ask",
            HookKind::Observe => "observe",
        }
    }
}

pub struct HookCtx {
    pub agent: String,
    pub env: Env,
    pub manifest: hm::Manifest,
    pub policy: ApprovalPolicy,
    pub model: String,
    pub pane: String,
}

#[derive(Debug, Clone)]
pub struct Escalation {
    pub tool: String,
    pub question: String,
    pub hash: String,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub tier: u8,
    pub verdict: Verdict,
    /// Rule id, never free text.
    pub rule: String,
    /// Code-fixed reason for the audit log (never model text, never prompt text).
    pub code: String,
    pub output: Option<Value>,
    pub escalation: Option<Escalation>,
}

impl Outcome {
    fn none(tier: u8, rule: &str, code: &str) -> Outcome {
        Outcome { tier, verdict: Verdict::NoDecision { reason: code.into() }, rule: rule.into(), code: code.into(), output: None, escalation: None }
    }
    fn escalate(rule: &str, code: &str, e: Escalation) -> Outcome {
        Outcome { escalation: Some(e), ..Outcome::none(2, rule, code) }
    }
}

// ---- tool text, paths, guards ---------------------------------------------------------------------

pub fn tool_text(tool: &str, input: &Value) -> String {
    let s = |k: &str| input.get(k).and_then(|v| v.as_str()).map(String::from);
    let t = match tool {
        "Bash" => s("command"),
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "Read" => s("file_path").or_else(|| s("notebook_path")),
        "WebFetch" => s("url"),
        _ => None,
    };
    t.unwrap_or_else(|| serde_json::to_string(input).unwrap_or_default())
}

fn input_paths(input: &Value) -> Vec<String> {
    ["file_path", "notebook_path", "path"].iter().filter_map(|k| input.get(*k).and_then(|v| v.as_str()).map(String::from)).collect()
}

/// Tools that write files.
fn is_write_tool(tool: &str) -> bool {
    matches!(tool, "Edit" | "MultiEdit" | "Write" | "NotebookEdit")
}

/// Tools the policy knows. Any other non-MCP name gets no decision.
const KNOWN_TOOLS: &[&str] = &[
    "Bash", "Edit", "MultiEdit", "Write", "NotebookEdit", "NotebookRead", "Read", "Grep", "Glob", "LS", "WebFetch", "WebSearch",
    "TodoWrite", "Task", "Agent", "ExitPlanMode", "EnterPlanMode", "BashOutput", "KillShell", "KillBash", "Skill",
];

/// MCP tools that are read only and may go on to tier 0 / the model. Every other `mcp__*` tool is tier 2.
/// Start empty: add exact tool names here, in code, never from the environment or the manifest.
const MCP_READONLY_ALLOW: &[&str] = &[];

/// Does any pattern match? A pattern that does not compile or whose matching fails (backtrack limit) counts as
/// a hit when `fail_hit` (tier 2: fail closed) and as a miss otherwise (tier 0: no rule applies).
fn pattern_hit(pats: &[String], text: &str, fail_hit: bool) -> bool {
    pats.iter().any(|p| match fancy_regex::Regex::new(p) {
        Ok(r) => r.is_match(text).unwrap_or(fail_hit),
        Err(_) => fail_hit,
    })
}

/// Tier 2 code guards: the rule id of the first that fires. They never reach the model.
fn guard(policy: &ApprovalPolicy, tool: &str, text: &str, input: &Value, cwd: &str, an: Option<&Analysis>) -> Option<&'static str> {
    if tool.starts_with("mcp__") && !MCP_READONLY_ALLOW.contains(&tool) {
        return Some("mcp");
    }
    // self-modification: the approval setup, instructions, charters and brains are never writable by an agent
    if is_write_tool(tool) {
        let base = if cwd.starts_with('/') { Path::new(cwd).to_path_buf() } else { PathBuf::from("/") };
        let root = resolve_path(cwd, Path::new("/"));
        for p in input_paths(input) {
            if let Some(r) = protected_rule(&p, &base, root.as_deref(), true) {
                return Some(r);
            }
            // a write that does not resolve, or lands outside the working directory, goes to the owner
            if !under_cwd(&p, cwd) {
                return Some("outside-cwd");
            }
        }
    }
    if let Some(an) = an {
        if let Some(r) = an.rule() {
            return Some(r);
        }
    }
    let named = format!("{tool}\n{text}");
    if DANGER_RE.is_match(&named) || an.is_some_and(|a| DANGER_RE.is_match(&a.norm)) {
        return Some("danger");
    }
    if MONEY_RE.is_match(&named) || an.is_some_and(|a| MONEY_RE.is_match(&a.norm)) {
        return Some("money");
    }
    if policy.tier2.tools.iter().any(|t| t == tool) {
        return Some("tier2.tools");
    }
    if tool == "Bash" && (pattern_hit(&policy.tier2.bash, text, true) || an.is_some_and(|a| pattern_hit(&policy.tier2.bash, &a.norm, true))) {
        return Some("tier2.bash");
    }
    if policy.tier2.outside_cwd && input_paths(input).iter().any(|p| !under_cwd(p, cwd)) {
        return Some("outside-cwd");
    }
    // a Bash command naming a path outside cwd (`cat ~/.ssh/id_rsa`, `ln -s /etc/x y`) goes to the owner too
    if policy.tier2.outside_cwd && an.is_some_and(|a| !words_under_cwd(&a.arg_words, cwd)) {
        return Some("outside-cwd");
    }
    None
}

/// Every argument word that is a path, or names something that exists, stays under cwd (also the value after `=`).
fn words_under_cwd(words: &[String], cwd: &str) -> bool {
    let base = Path::new(cwd);
    words.iter().all(|w| {
        let cands = [w.as_str(), w.split_once('=').map(|(_, v)| v).unwrap_or("")];
        cands.iter().all(|c| {
            if c.is_empty() || (c.starts_with('-') && !c.contains('/')) {
                return true;
            }
            let looks = c.starts_with('/') || c.starts_with('~') || c.contains('/') || c.contains("..");
            let exists = base.join(c).symlink_metadata().is_ok();
            !(looks || exists) || resolve_path(c, base).is_some_and(|r| under_cwd(&r.to_string_lossy(), cwd))
        })
    })
}

/// Tier 0: a path tool listed in `tier0.tools` with every path under cwd, or a Bash command matching a
/// `tier0.bash` pattern (search semantics) that is one plain command (no `; & | ` > < $(` or newline), is
/// clean under the shell analysis, and names no path outside cwd.
fn tier0(policy: &ApprovalPolicy, tool: &str, text: &str, input: &Value, cwd: &str, an: Option<&Analysis>) -> Option<&'static str> {
    if policy.tier0.tools.iter().any(|t| t == tool) {
        let paths = input_paths(input);
        if !paths.is_empty() && paths.iter().all(|p| under_cwd(p, cwd)) {
            return Some("tier0.tools");
        }
    }
    if tool == "Bash" && !SHELL_META_RE.is_match(text) && pattern_hit(&policy.tier0.bash, text, false) {
        let an = an?;
        if !an.clean() {
            return None;
        }
        let path_ok = words_under_cwd(&an.arg_words, cwd);
        if path_ok {
            return Some("tier0.bash");
        }
    }
    None
}

fn pretty_head(input: &Value) -> String {
    head(&serde_json::to_string_pretty(input).unwrap_or_default(), 4000)
}

// ---- evaluation -------------------------------------------------------------------------------------

fn allow_permission(rule: &str, tier: u8, code: &str) -> Outcome {
    Outcome {
        tier,
        verdict: Verdict::Allow { reason: code.into() },
        rule: rule.into(),
        code: code.into(),
        output: Some(json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow"}}})),
        escalation: None,
    }
}

/// The shell analysis on a worker thread with a deadline: a pathological input must not hang the hook.
fn analyze_bounded(text: &str, cwd: &str) -> Analysis {
    let (tx, rx) = std::sync::mpsc::channel();
    let (t, c) = (text.to_string(), cwd.to_string());
    std::thread::spawn(move || {
        let _ = tx.send(analyze(&t, &c));
    });
    rx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| Analysis {
        opaque: Some("analysis timed out"),
        norm: String::new(),
        ..Analysis::default()
    })
}

pub fn evaluate_permission(input: &Value, ctx: &HookCtx) -> Outcome {
    let tool = input.get("tool_name").and_then(|t| t.as_str()).unwrap_or("").to_string();
    if tool.is_empty() {
        return Outcome::none(0, "error", "no tool_name");
    }
    let empty = json!({});
    let tin = input.get("tool_input").unwrap_or(&empty);
    let cwd = input.get("cwd").and_then(|c| c.as_str()).unwrap_or("");
    let is_mcp = tool.starts_with("mcp__");
    if !is_mcp && !KNOWN_TOOLS.contains(&tool.as_str()) {
        return Outcome::none(0, "unknown-tool", "unknown tool name: no decision");
    }
    let text = tool_text(&tool, tin);
    let an = (tool == "Bash").then(|| analyze_bounded(&text, cwd));
    // redact the whole (bounded) text first, cut to the title length after: a cut must not split a secret
    let question = one_line(&redact(&format!("{tool}: {}", one_line(&text, 8000))), 110);
    let esc = |question: String| Escalation { tool: tool.clone(), question, hash: digest(&format!("{tool}\n{text}")) };
    if let Some(rule) = guard(&ctx.policy, &tool, &text, tin, cwd, an.as_ref()) {
        return Outcome::escalate(rule, "tier 2 guard", esc(question));
    }
    if let Some(rule) = tier0(&ctx.policy, &tool, &text, tin, cwd, an.as_ref()) {
        return allow_permission(rule, 0, "tier 0 rule");
    }
    // the model, as approver.py, on a synthesized dialog
    let (skill, _) = match read_skill(&ctx.manifest) {
        Ok(x) => x,
        Err(_) => return Outcome::none(2, "error", "skill unreadable"),
    };
    let dlg = Dialog {
        kind: "permission".into(),
        question: question.clone(),
        options: vec![(1, "Yes".into()), (2, "No".into())],
        region: text.clone(),
        hash: digest(&format!("{tool}\n{text}")),
        text: format!("Tool: {tool}\nInput:\n{}", pretty_head(tin)),
    };
    let limits = hard_limits(&ctx.env.root, &ctx.agent);
    let (action, digit, _label, _reason) =
        decide_with(&ctx.env, &ctx.agent, &dlg, &skill, &ctx.model, limits.as_deref(), model_timeout());
    match (action, digit.as_deref()) {
        (Action::Answer, Some("1")) => allow_permission("model", 1, "model chose yes"),
        (Action::Answer, Some("2")) => Outcome {
            tier: 1,
            verdict: Verdict::Deny { message: "herdr-declare: the approval policy declined this call".into() },
            rule: "model".into(),
            code: "model chose no".into(),
            output: Some(json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {
                "behavior": "deny", "message": "herdr-declare: the approval policy declined this call"}}})),
            escalation: None,
        },
        // D2: a model refusal or failure is not an escalation; it goes to the digest feed only
        _ => Outcome::none(2, "model", "model escalated or failed"),
    }
}

pub fn evaluate_ask(input: &Value, ctx: &HookCtx) -> Outcome {
    let tool = input.get("tool_name").and_then(|t| t.as_str()).unwrap_or("AskUserQuestion").to_string();
    let empty = json!({});
    let tin = input.get("tool_input").unwrap_or(&empty);
    let Some(questions) = tin.get("questions").and_then(|q| q.as_array()).filter(|q| !q.is_empty()) else {
        return Outcome::none(0, "error", "no questions");
    };
    let hash = digest(&canonical(tin));
    let esc = |q: String| Escalation { tool: tool.clone(), question: q, hash: hash.clone() };
    let started = Instant::now();
    let (skill, _) = match read_skill(&ctx.manifest) {
        Ok(x) => x,
        Err(_) => return Outcome::none(2, "error", "skill unreadable"),
    };
    let limits = hard_limits(&ctx.env.root, &ctx.agent);
    let mut answers = serde_json::Map::new();
    for q in questions {
        let qtext = q.get("question").and_then(|t| t.as_str()).unwrap_or("").to_string();
        let opts: Vec<(String, Option<String>)> = q
            .get("options")
            .and_then(|o| o.as_array())
            .map(|a| {
                a.iter()
                    .map(|o| {
                        (
                            o.get("label").and_then(|l| l.as_str()).unwrap_or("").to_string(),
                            o.get("description").and_then(|d| d.as_str()).filter(|d| !d.is_empty()).map(String::from),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if q.get("multiSelect").and_then(|m| m.as_bool()) == Some(true) {
            return Outcome::escalate("ask.multiselect", "multi-select question", esc(one_line(&redact(&qtext), 110)));
        }
        if qtext.is_empty() || opts.len() < 2 || opts.iter().any(|(l, _)| l.is_empty()) {
            return Outcome::escalate("ask.shape", "question without usable options", esc(one_line(&redact(&qtext), 110)));
        }
        let left = ASK_DEADLINE.saturating_sub(started.elapsed());
        if left.is_zero() {
            return Outcome::none(0, "ask.deadline", "100 s deadline reached");
        }
        let options: Vec<(u32, String)> = opts
            .iter()
            .enumerate()
            .map(|(i, (l, d))| (i as u32 + 1, match d { Some(d) => format!("{l} {d}"), None => l.clone() }))
            .collect();
        let body = options
            .iter()
            .map(|(n, l)| format!("{n}. {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        let dlg = Dialog {
            kind: "ask".into(),
            question: head(&qtext, 160),
            region: format!("{qtext}\n{body}"),
            hash: digest(&format!("{qtext}\n{body}")),
            text: format!("{qtext}\n\n{body}\nEnter to select"),
            options,
        };
        let timeout = model_timeout().min(left);
        let t0 = Instant::now();
        let (action, digit, _label, reason) = decide_with(&ctx.env, &ctx.agent, &dlg, &skill, &ctx.model, limits.as_deref(), timeout);
        if action == Action::Answer {
            let n: usize = digit.as_deref().and_then(|d| d.parse().ok()).unwrap_or(0);
            if let Some((label, desc)) = n.checked_sub(1).and_then(|i| opts.get(i)) {
                // the chosen option is checked like a command: push, deploy, money, permission changes
                let chosen = format!("{label} {}", desc.clone().unwrap_or_default());
                if DANGER_RE.is_match(&chosen) || MONEY_RE.is_match(&chosen) || FORBIDDEN_OPTION_RE.is_match(&chosen) || ASK_RISK_RE.is_match(&chosen) {
                    return Outcome::escalate("ask.option", "chosen option is a tier 2 action", esc(one_line(&redact(&qtext), 110)));
                }
                answers.insert(qtext.clone(), Value::String(label.clone()));
                continue;
            }
        }
        // a call that used up its whole timeout is the deadline, not a verdict
        if reason.starts_with("model call failed") && t0.elapsed() >= timeout.saturating_sub(Duration::from_millis(500)) {
            return Outcome::none(0, "ask.deadline", "model call timed out");
        }
        return Outcome::none(2, "model", "model escalated or failed");
    }
    Outcome {
        tier: 1,
        verdict: Verdict::Allow { reason: "model answered every question".into() },
        rule: "model".into(),
        code: "model answered every question".into(),
        output: Some(json!({"hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "permissionDecisionReason": "herdr-declare: the policy model answered every question",
            "updatedInput": {"questions": tin.get("questions").cloned().unwrap_or(Value::Null), "answers": Value::Object(answers)}}})),
        escalation: None,
    }
}

pub fn hook_permission(input: &Value, ctx: &HookCtx) -> (Verdict, Option<Value>) {
    let o = evaluate_permission(input, ctx);
    (o.verdict, o.output)
}

pub fn hook_ask(input: &Value, ctx: &HookCtx) -> (Verdict, Option<Value>) {
    let o = evaluate_ask(input, ctx);
    (o.verdict, o.output)
}

// ---- the process entry ----------------------------------------------------------------------------------

fn fallback_log_dir() -> PathBuf {
    if let Ok(l) = std::env::var("ORCH_LOG") {
        if let Some(p) = Path::new(&hm::expand_user(&l)).parent() {
            return p.to_path_buf();
        }
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/Logs/herdr-declare")
}

fn iso_now() -> String {
    hm::now_local().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn identity_ok(env: &Env, agent: &str) -> bool {
    let Some(pane) = std::env::var("HERDR_PANE_ID").ok().filter(|p| !p.is_empty()) else { return false };
    let state = std::env::var("ORCH_DECLARE_STATE")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| env.root.join(hm::DECLARED_DIR).join("state.json"));
    if let Some(p) = std::fs::read_to_string(state)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("agents")?.get(agent)?.get("pane_id")?.as_str().map(String::from))
    {
        if p == pane {
            return true;
        }
    }
    Client::new().with_timeout(Duration::from_secs(2)).agent_get(agent).ok().flatten().is_some_and(|a| a.pane_id == pane)
}

pub fn load_ctx(agent: &str) -> Result<HookCtx, String> {
    let cfg = hm::load(None).map_err(|e| e.to_string())?;
    let env = Env::from_config(&cfg);
    let manifest = hm::read_manifest(&env.config_path).map_err(|e| e.to_string())?;
    let decl = manifest.agents().into_iter().find(|a| a.name == agent).ok_or("agent not declared")?;
    let policy = decl.approvals.as_deref().and_then(|a| manifest.policy_for(a)).ok_or("agent has no approvals policy")?;
    let model = manifest
        .agents()
        .into_iter()
        .find(|a| a.builtin)
        .and_then(|a| a.spec.get("model").and_then(|m| m.as_str()).map(String::from))
        .unwrap_or_else(|| "sonnet".into());
    Ok(HookCtx { agent: agent.into(), env, manifest, policy, model, pane: std::env::var("HERDR_PANE_ID").unwrap_or_default() })
}

fn record(
    event: &str, agent: &str, input: &Value, mode: &str, o: Option<&Outcome>, ms: u128,
) -> Value {
    let empty = json!({});
    let tin = input.get("tool_input").unwrap_or(&empty);
    let canon = canonical(tin);
    let mut m = serde_json::Map::new();
    m.insert("ts".into(), iso_now().into());
    m.insert("agent".into(), agent.into());
    m.insert("event".into(), event.into());
    m.insert("session".into(), input.get("session_id").cloned().filter(|s| s.is_string()).unwrap_or(Value::Null));
    m.insert("tool".into(), input.get("tool_name").cloned().filter(|s| s.is_string()).unwrap_or(Value::Null));
    m.insert("digest".into(), format!("sha256:{}", sha256_hex(canon.as_bytes())).into());
    m.insert("len".into(), canon.len().into());
    if let Some(o) = o {
        m.insert("tier".into(), o.tier.into());
        m.insert("verdict".into(), o.verdict.as_str().into());
        m.insert("rule".into(), o.rule.clone().into());
        m.insert("reason".into(), one_line(&o.code, 200).into());
    } else {
        m.insert("tier".into(), Value::Null);
        m.insert("verdict".into(), "none".into());
        m.insert("rule".into(), "error".into());
        m.insert("reason".into(), "hook error".into());
    }
    m.insert("mode".into(), mode.into());
    m.insert("ms".into(), (ms as u64).into());
    Value::Object(m)
}

/// How a hook process runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Rendered hook: environment overrides are ignored, shadow mode returns at once and computes in a child.
    Hook,
    /// The detached child of a shadow-mode hook: computes and logs, prints nothing.
    ShadowChild,
    /// Scratch test harness only (`policy hook-test`): honours the environment, runs inline. Never rendered.
    Trusted,
}

/// A hook inherits its environment from the agent's own session, which the agent can influence. Drop
/// everything that could redirect the manifest, state, notify, the model binary or the model endpoint; the
/// root comes from the `--root` the rendered command carries (set before this runs).
fn scrub_env() {
    let drop_exact = [
        "ANTHROPIC_BASE_URL", "ANTHROPIC_BEDROCK_BASE_URL", "ANTHROPIC_VERTEX_BASE_URL", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY",
        "http_proxy", "https_proxy", "all_proxy", "NODE_OPTIONS", "NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "SSL_CERT_DIR", "PYTHONPATH",
        "PYTHONHOME", "BASH_ENV", "ENV",
    ];
    let keys: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(k, _)| k)
        .filter(|k| {
            let k = k.to_string_lossy();
            k.starts_with("ORCH_") || k.starts_with("HERDR_DECLARE") || k.starts_with("DYLD_") || k.starts_with("LD_") || drop_exact.contains(&k.as_ref())
        })
        .collect();
    // SAFETY: called first thing in a hook process, before any thread is started.
    unsafe {
        for k in keys {
            std::env::remove_var(k);
        }
        std::env::set_var("PATH", "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin:/usr/sbin:/sbin");
    }
}

/// Entry of `herdr-declare hook <kind> --agent N`. Always exit 0; prints the JSON decision or nothing.
pub fn run_hook(kind: HookKind, agent: &str) -> i32 {
    run_hook_as(kind, agent, RunMode::Hook)
}

pub fn run_hook_as(kind: HookKind, agent: &str, run: RunMode) -> i32 {
    if run != RunMode::Trusted {
        scrub_env();
    }
    let t0 = Instant::now();
    // hook-level watchdog: whatever happens, exit 0 with no further output before Claude Code's own timeout
    std::thread::spawn(|| {
        std::thread::sleep(WATCHDOG);
        std::process::exit(0);
    });
    let _ = std::panic::catch_unwind(|| inner(kind, agent, t0, run));
    0
}

/// Shadow mode: hand the input to a detached child (stdin from an unlinked temp file) and return.
fn spawn_shadow_child(kind: HookKind, agent: &str, buf: &str, dir: &Path) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let _ = std::fs::create_dir_all(dir);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!(".hook-in-{}-{nanos}", std::process::id()));
    let ok = std::fs::write(&tmp, buf).is_ok();
    let file = std::fs::File::open(&tmp);
    let _ = std::fs::remove_file(&tmp);
    let (true, Ok(file)) = (ok, file) else { return };
    let _ = std::process::Command::new(exe)
        .args(["hook", kind.name(), "--agent", agent, "--shadow-child", "--root"])
        .arg(hd_manifest::repo_root())
        .stdin(std::process::Stdio::from(file))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn();
}

fn inner(kind: HookKind, agent: &str, t0: Instant, run: RunMode) {
    let mut buf = String::new();
    if std::io::stdin().take(STDIN_CAP).read_to_string(&mut buf).is_err() {
        return;
    }
    let ctx = load_ctx(agent);
    let log_dir = ctx.as_ref().map(|c| c.env.policy_dir()).unwrap_or_else(|_| fallback_log_dir().join("policy"));
    let Ok(input) = serde_json::from_str::<Value>(&buf) else {
        append_line(&log_dir.join("audit.jsonl"), &record(kind.name(), agent, &json!({}), "live", None, t0.elapsed().as_millis()).to_string());
        return;
    };
    let Ok(ctx) = ctx else {
        append_line(&log_dir.join("audit.jsonl"), &record(kind.name(), agent, &input, "live", None, t0.elapsed().as_millis()).to_string());
        return;
    };
    let mode = ctx.policy.hooks;
    if mode == Mode::Off {
        return;
    }
    if mode == Mode::Shadow && run == RunMode::Hook {
        // never make the agent wait for a shadow verdict: compute it detached
        spawn_shadow_child(kind, agent, &buf, &ctx.env.policy_dir());
        return;
    }
    if !identity_ok(&ctx.env, agent) {
        return;
    }
    let mode_s = if mode == Mode::Live { "live" } else { "shadow" };
    let dir = ctx.env.policy_dir();
    if kind == HookKind::Observe {
        if mode == Mode::Shadow {
            let canon = canonical(input.get("tool_input").unwrap_or(&json!({})));
            let v = json!({"ts": iso_now(), "agent": agent, "digest": format!("sha256:{}", sha256_hex(canon.as_bytes())),
                           "event": "observe", "ran": true});
            append_line(&dir.join("shadow.jsonl"), &v.to_string());
        }
        return;
    }
    let outcome = if kind == HookKind::Permission { evaluate_permission(&input, &ctx) } else { evaluate_ask(&input, &ctx) };
    let ms = t0.elapsed().as_millis();
    let mut rec = record(kind.name(), agent, &input, mode_s, Some(&outcome), ms);
    if mode == Mode::Shadow {
        if run == RunMode::Trusted {
            println!("{{\"shadow_would\": \"{}\", \"rule\": \"{}\"}}", outcome.verdict.as_str(), outcome.rule);
        }
        rec["would"] = outcome.verdict.as_str().into();
        append_line(&dir.join("shadow.jsonl"), &rec.to_string());
        return;
    }
    append_line(&dir.join("audit.jsonl"), &rec.to_string());
    if outcome.verdict.as_str() != "allow" {
        append_line(&dir.join("shadow.jsonl"), &rec.to_string()); // D2: the digest feed of everything denied
    }
    if let Some(e) = &outcome.escalation {
        escalate_hook(&ctx.env, agent, &ctx.pane, &e.tool, &e.question, &e.hash, &outcome.rule);
    }
    if let Some(out) = &outcome.output {
        println!("{out}");
    }
}
