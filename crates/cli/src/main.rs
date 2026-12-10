//! herdr-declare: the Rust engine behind the shell wrapper `.herdr-declared/bin/herdr-declare`.
use clap::{Parser, Subcommand};
use hd_manifest as hm;
use std::path::PathBuf;
use std::process::ExitCode;

mod declare_cmd;
mod machine_cmd;
mod inbox_cmd;
mod mcp;
mod on_push;
mod plugin_cmd;
mod policy_cmd;
mod queue_cmd;
mod root;
mod runner_cmd;
mod status_cmd;
mod wave2;

#[derive(Parser)]
#[command(name = "herdr-declare", version, about = "Declared agents, loops and approvals for herdr")]
struct Cli {
    /// The managed repo (default: HERDR_DECLARE_ROOT, else the nearest directory up from the cwd holding .herdr-declared/.herdr-declare.yml)
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Check the manifest (default: this repo's)
    Validate { path: Option<PathBuf> },
    /// Show what apply would change (read-only)
    Plan {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(long = "git-repo")]
        git_repo: Option<PathBuf>,
        #[arg(long)]
        pager: bool,
    },
    /// Make herdr match the manifest
    Apply {
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(long)]
        yes: bool,
    },
    /// MCP server over stdio so a parent Claude Code session can control declared machines
    Mcp,
    /// Run the keepalive supervisor once
    Supervisor {
        #[arg(long)]
        dry: bool,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Screen-approval sweep
    Approvals {
        #[arg(long)]
        dry: bool,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        check: bool,
    },
    /// Claude Code hook entry points
    Hook {
        #[command(subcommand)]
        kind: HookKind,
    },
    /// Approval policy tools
    Policy {
        #[command(subcommand)]
        kind: PolicyKind,
    },
    /// Job runner
    Runner {
        #[arg(long)]
        status: bool,
    },
    /// Open a world
    Open {
        /// World name (omit with --pick to choose from a list)
        world: Option<String>,
        #[arg(long)]
        worktree: Option<String>,
        /// Print the commands, run nothing
        #[arg(long)]
        dry: bool,
        /// Ask which world on the terminal
        #[arg(long)]
        pick: bool,
    },
    /// Export the live herdr layout as manifest YAML
    Export {
        /// Print the herdr-lazy plugin list instead
        #[arg(long)]
        plugins: bool,
    },
    /// herdr key bindings
    Keys {
        #[command(subcommand)]
        kind: KeysKind,
    },
    /// The owner queue: agents ask, the owner answers in a herdr tab
    Queue {
        #[command(subcommand)]
        sub: Option<queue_cmd::QueueCmd>,
        /// Open the queue app in a popup
        #[arg(long)]
        popup: bool,
        /// Push 5 sample items (development)
        #[arg(long)]
        seed: bool,
    },
    /// One status view per repo: milestones, who is blocked on what, what needs the owner
    Status {
        #[command(subcommand)]
        sub: Option<status_cmd::StatusCmd>,
        /// Print the gathered data as JSON
        #[arg(long)]
        json: bool,
        /// Clear and re-render every 30 seconds
        #[arg(long)]
        watch: bool,
        /// Write status.md and index.html into DIR (default: status.out), only when the content changed
        #[arg(long, value_name = "DIR", num_args = 0..=1)]
        write: Option<Option<PathBuf>>,
    },
    /// Agent-to-agent inbox (the intercom): send, reply, list, thread, log, relay, install-hooks (`mail` still works)
    #[command(alias = "mail")]
    Inbox {
        #[command(subcommand)]
        sub: inbox_cmd::InboxCmd,
    },
    /// Prompt the coordinator agent
    Talk { text: Option<String> },
    /// Show the approval suggestion for the focused pane
    AskHere,
    /// Print the manifest JSON Schema (--write: .herdr-declared/schema.json)
    Schema {
        #[arg(long)]
        write: bool,
    },
    /// Read-only health check
    Doctor,
    /// Plugin action entry point (no TTY)
    Action { id: String },
    /// Plugin startup hook
    Startup,
    /// Build and link the plugin
    Up,
    /// Declared macOS VMs
    Machine {
        #[command(subcommand)]
        kind: machine_cmd::MachineKind,
    },
}

#[derive(Subcommand)]
enum HookKind {
    Permission {
        #[arg(long)]
        agent: String,
    },
    Ask {
        #[arg(long)]
        agent: String,
    },
    Observe {
        #[arg(long)]
        agent: String,
    },
}

#[derive(Subcommand)]
enum PolicyKind {
    Detect {
        file: PathBuf,
    },
    Decide {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        dialog: PathBuf,
    },
    /// Render (or remove) our hook entries in <worktree>/.claude/settings.local.json
    RenderHooks {
        #[arg(long)]
        agent: String,
        #[arg(long)]
        worktree: PathBuf,
        #[arg(long)]
        bin: Option<PathBuf>,
        /// also render the PostToolUse observe hook
        #[arg(long)]
        shadow: bool,
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Subcommand)]
enum KeysKind {
    Plan {
        /// herdr config.toml (default ~/.config/herdr/config.toml)
        #[arg(long = "herdr-config")]
        herdr_config: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<PathBuf>,
    },
    Apply {
        #[arg(long = "herdr-config")]
        herdr_config: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<PathBuf>,
        /// Reload herdr after writing (default only for the real config.toml)
        #[arg(long)]
        reload: bool,
        #[arg(long)]
        no_reload: bool,
    },
}

fn not_implemented() -> ExitCode {
    eprintln!("not implemented in rust yet");
    ExitCode::from(2)
}

/// `orchconf.py --validate [PATH]`: same stdout, stderr and exit codes.
fn validate(path: Option<PathBuf>) -> ExitCode {
    let p = hm::config_path(path.as_deref());
    let shown = p.to_string_lossy().into_owned();
    let doc = match hm::load_doc(&p) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("INVALID {shown}: {e}");
            return ExitCode::from(1);
        }
    };
    let root = hm::repo_root_of(&p);
    let errs = hm::validate_manifest(&doc, &root);
    if !errs.is_empty() {
        eprintln!("INVALID {shown}:");
        for e in errs {
            eprintln!("  - {e}");
        }
        return ExitCode::from(1);
    }
    let raw = hm::manifest_to_raw(&doc, &root);
    let n = |k: &str| raw.get(k).and_then(|v| v.as_array()).map_or(0, |a| a.len());
    let skills = doc.get("skills").and_then(|s| s.as_map()).map_or(0, |m| m.len());
    println!(
        "OK {shown}: {} agents, {} rules, {} schedules, {} loops, {skills} skills",
        n("agent"),
        n("rule"),
        n("schedule"),
        n("loop")
    );
    ExitCode::SUCCESS
}

fn schema(write: bool) -> ExitCode {
    let mut text = serde_json::to_string_pretty(&hm::json_schema()).unwrap_or_default();
    text.push('\n');
    if !write {
        print!("{text}");
        return ExitCode::SUCCESS;
    }
    let path = hm::repo_root().join(hm::DECLARED_DIR).join("schema.json");
    let tmp = path.with_extension(format!("json.tmp{}", std::process::id()));
    let res = std::fs::write(&tmp, &text).and_then(|_| std::fs::rename(&tmp, &path));
    match res {
        Ok(()) => {
            println!("wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("schema: cannot write {}: {e}", path.display());
            let _ = std::fs::remove_file(&tmp);
            ExitCode::from(1)
        }
    }
}

fn kind_args(k: KeysKind) -> wave2::KeysArgs {
    match k {
        KeysKind::Plan { herdr_config, manifest } => {
            wave2::KeysArgs { apply: false, herdr_config, manifest, reload: false, no_reload: true }
        }
        KeysKind::Apply { herdr_config, manifest, reload, no_reload } => {
            wave2::KeysArgs { apply: true, herdr_config, manifest, reload, no_reload }
        }
    }
}

fn main() -> ExitCode {
    // hook commands are parsed by hand: a clap error would exit 2 and block the agent's tool call
    if let Some(c) = policy_cmd::hook_precheck() {
        return c;
    }
    let cli = Cli::parse();
    if let Some(c) = root::setup(cli.root, &cli.cmd) {
        return c;
    }
    match cli.cmd {
        Cmd::Validate { path } => validate(path),
        Cmd::Schema { write } => schema(write),
        Cmd::Open { world, worktree, dry, pick } => wave2::open(world, worktree, dry, pick),
        Cmd::Export { plugins } => wave2::export(plugins),
        Cmd::Keys { kind } => wave2::keys(kind_args(kind)),
        Cmd::Queue { sub, popup, seed } => queue_cmd::run(sub, popup, seed),
        Cmd::Status { sub, json, watch, write } => status_cmd::run(sub, json, watch, write),
        Cmd::Inbox { sub } => inbox_cmd::run(sub),
        Cmd::Action { id } => wave2::action(&id),
        Cmd::Startup => wave2::startup(),
        Cmd::Doctor => plugin_cmd::doctor(),
        Cmd::Up => plugin_cmd::up(),
        Cmd::Plan { config, state, git_repo, pager: _ } => declare_cmd::declare(false, config, state, git_repo, false),
        Cmd::Apply { config, state, yes } => declare_cmd::declare(true, config, state, None, yes),
        Cmd::Supervisor { dry, config } => declare_cmd::supervisor(dry, config),
        Cmd::Approvals { dry, agent, check } => policy_cmd::approvals(dry, agent, check),
        Cmd::Hook { kind } => match kind {
            HookKind::Permission { agent } => policy_cmd::hook(hd_policy::HookKind::Permission, &agent),
            HookKind::Ask { agent } => policy_cmd::hook(hd_policy::HookKind::Ask, &agent),
            HookKind::Observe { agent } => policy_cmd::hook(hd_policy::HookKind::Observe, &agent),
        },
        Cmd::Policy { kind } => match kind {
            PolicyKind::Detect { file } => policy_cmd::detect(&file),
            PolicyKind::Decide { agent, dialog } => policy_cmd::decide(&agent, &dialog),
            PolicyKind::RenderHooks { agent, worktree, bin, shadow, remove } => {
                policy_cmd::render_hooks(&agent, &worktree, bin, shadow, remove)
            }
        },
        Cmd::Runner { status } => runner_cmd::runner(status),
        Cmd::Machine { kind } => machine_cmd::machine(kind),
        Cmd::Mcp => mcp::run(),
        Cmd::Talk { .. } | Cmd::AskHere => not_implemented(),
    }
}
