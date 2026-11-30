//! hd-policy: approvals. Hook commands (PermissionRequest, AskUserQuestion), the screen fallback
//! (approver.py port), shadow and audit logs, and rendering hooks into settings.local.json.
#![allow(clippy::too_many_arguments, clippy::collapsible_if)] // the checks mirror approver.py one to one
mod dialog;
mod env;
mod escalate;
mod hook;
mod model;
mod render;
mod screen;
mod shellguard;
mod util;

pub use dialog::{detect, digest, parse_options, Dialog, DANGER_RE, FORBIDDEN_OPTION_RE};
pub use env::Env;
pub use hook::{
    evaluate_ask, evaluate_permission, hook_ask, hook_permission, load_ctx, run_hook, run_hook_as, RunMode, tool_text, HookCtx, HookKind, Outcome,
    Tier, Verdict,
};
pub use model::{ask_model, build_prompt, decide, decide_with, hard_limits, Action};
pub use render::{plan_hooks_mode, render_hooks, render_hooks_mode, Change, ChangeKind};
pub use screen::{check, handle_blocked, read_skill, screen_targets, sweep, Fingerprint, Run};
pub use util::splitlines;

/// Mode of a policy (`off`, `shadow`, `live`), re-exported from the manifest crate.
pub use hd_manifest::Mode;
