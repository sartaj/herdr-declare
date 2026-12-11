//! JSON Schema of the manifest, generated from these mirror types (editor support; the checks in
//! `manifest.rs` and `raw.rs` stay the authority).
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

type Map<T> = BTreeMap<String, T>;

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Workspace {
    /// Workspace label in herdr.
    name: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Launch {
    /// Model, no spaces. Default `opus`.
    model: Option<String>,
    /// Default `[ScheduleWakeup]`.
    extra_tools: Option<Vec<String>>,
    /// Default `dontAsk`.
    permission_mode: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct DefaultAgent {
    base: Option<String>,
    lead: Option<bool>,
    /// Placeholders: `{employees_dir}`, `{name}`.
    state_file: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Defaults {
    launch: Option<Launch>,
    agent: Option<DefaultAgent>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Agent {
    /// Only `coordinator` (needs reports_to); the role is otherwise derived.
    role: Option<String>,
    agent_type: Option<String>,
    bucket: Option<String>,
    state_file: Option<String>,
    supervised: Option<bool>,
    base: Option<String>,
    lead: Option<bool>,
    enabled: Option<bool>,
    model: Option<String>,
    extra_tools: Option<Vec<String>>,
    permission_mode: Option<String>,
    /// `all` or the name of an `approval_policies` entry.
    approvals: Option<String>,
    /// `true` marks the built-in supervisor.
    builtin: Option<bool>,
    skill: Option<String>,
    /// Built-in only: `recommended`.
    strategy: Option<String>,
    /// Built-in only: `60s`, `5m`, `1h`, `1d`.
    #[schemars(regex(pattern = r"^[1-9][0-9]*[smhd]$"))]
    every: Option<String>,
    reports_to: Option<String>,
    skills: Option<Vec<String>>,
    /// Old names of this agent (renamed in place by apply).
    renamed_from: Option<Vec<String>>,
    /// Old names whose ledger items move to this agent.
    merged_from: Option<Vec<String>>,
    /// Names declared under `subagents`.
    subagents: Option<Vec<String>>,
    /// A machine declared under `machines`: the agent runs in that VM's herdr.
    machine: Option<String>,
    /// How apply starts this agent's session when none is running.
    start: Option<StartDecl>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct StartDecl {
    /// Agent kind for `herdr agent start` (default `claude`).
    kind: Option<String>,
    /// Extra arguments for the agent executable.
    args: Option<Vec<String>>,
    /// A file whose text is sent as the first prompt (relative to the repo).
    prompt_file: Option<String>,
    /// Passed as `--permission-mode` (claude only); falls back to the agent's `permission_mode`.
    permission_mode: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct QueueTab {
    workspace: String,
    name: String,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct IntercomDeclSchema {
    /// Default true when the block exists.
    enabled: Option<bool>,
    /// The JSONL inbox log (default `.herdr-declared/inbox.jsonl`, or an existing `mail.jsonl` beside it; `HERDR_DECLARE_INBOX` overrides, the old `HERDR_DECLARE_MAIL` too).
    path: Option<String>,
    /// Agents a human types into (the chief of staff). Inbox messages are never typed into them; their hooks deliver it.
    front: Option<Vec<String>>,
    /// An agent that takes messages other agents address to a front agent and sends it only digests.
    liaison: Option<String>,
    /// Senders whose messages to a front agent skips the liaison (for example `queue`, `imessage`).
    direct: Option<Vec<String>>,
    /// Show a herdr notification when a message for a front agent finds no hook waiter.
    notify: Option<bool>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct QueueDeclSchema {
    /// Default true when the block exists.
    enabled: Option<bool>,
    /// The JSONL log (default `.herdr-declared/queue.jsonl`).
    path: Option<String>,
    /// A herdr tab that runs `herdr-declare queue tui`, created by apply when missing.
    tab: Option<QueueTab>,
    /// Show a herdr notification for a new high-priority item.
    notify: Option<bool>,
    /// An agent (declared under `agents`) that relays items to the owner with Claude's question UI; `push` wakes it.
    agent: Option<String>,
    /// A command and arguments run detached once per pushed item, with the item's JSON on stdin (never in argv).
    /// Items open when this is first set are handed off too (docs/status.md).
    on_push: Option<Vec<String>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct StatusDeclSchema {
    /// Milestones file (`## M1 Name` sections with status, target, owner, next, blocked lines). Relative to the repo root.
    milestones: Option<String>,
    /// Directory of daily summaries; the newest `*.md` is the latest.
    daily_dir: Option<String>,
    /// Directory `status --write` and `status tick` write `index.html` and `status.md` into.
    out: Option<String>,
    /// Address of the page, added to notifications.
    url: Option<String>,
    /// A command and arguments run once per blocked transition, the message on stdin.
    notify: Option<Vec<String>>,
    /// agent name -> state file; its `## Blocked` section explains why the agent is blocked.
    state_files: Option<Map<String>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(untagged)]
#[allow(dead_code)]
enum SubagentSrc {
    Path(String),
    Decl(SubagentDecl),
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct SubagentDecl {
    /// Source file of `<name>.md`.
    source: String,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Provision {
    /// Homebrew formulae, installed once per new VM.
    brew: Option<Vec<String>>,
    /// Global npm packages.
    npm: Option<Vec<String>>,
    /// Shell commands, run in order.
    run: Option<Vec<String>>,
    /// Install herdr and build herdr-declare inside the VM.
    herdr: Option<bool>,
    /// Homebrew casks, `brew install --cask` (for example `google-chrome`).
    casks: Option<Vec<String>>,
    /// Install Homebrew (non-interactive; needs passwordless sudo) before the other steps, for a VM from a bare install.
    homebrew: Option<bool>,
    /// Debian packages for `os: linux`: `apt-get update`, then `apt-get install -y` (passwordless sudo).
    apt: Option<Vec<String>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct TccDecl {
    /// Bundle id (`com.apple.Terminal`) or absolute path (`/opt/homebrew/bin/tart-guest-agent`).
    client: String,
    /// `ScreenCapture`, `Accessibility`, `AppleEvents`, `ListenEvent`, `PostEvent`, `SystemPolicyAllFiles`, `Camera`, `Microphone`.
    services: Vec<String>,
    /// AppleEvents only: the app the client may script, default `com.apple.systemevents`.
    target: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct LoginDecl {
    /// `google`.
    site: String,
    /// Secret name (in secrets.names) holding the account name.
    user: String,
    /// Secret name (in secrets.names) holding the password.
    password: String,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct BrowserDecl {
    /// `google-chrome` (install it with provision casks).
    app: String,
    /// Guest path of the Chrome user-data dir, default `~/.herdr-vm/chrome-profile`.
    profile: Option<String>,
    /// Remote debugging port, default 9222.
    cdp_port: Option<u16>,
    /// Sign these accounts in once, over the debugging port, with secrets read from the guest's gopass.
    logins: Option<Vec<LoginDecl>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct GuestDecl {
    /// `scutil --set` LocalHostName, HostName and ComputerName.
    hostname: Option<String>,
    /// `rotate`: a random admin password made on the Mac, kept in gopass at `<secrets.prefix>/admin-password`, set in the guest with auto-login kept. Once. Needs `secrets`.
    admin_password: Option<String>,
    /// `key_only`: install the Mac user's public key and turn off password and keyboard-interactive ssh logins.
    ssh: Option<String>,
    /// Host path of the public key for `ssh: key_only`, default `~/.ssh/id_ed25519.pub`.
    ssh_pubkey: Option<String>,
    /// `off`: disable the screensharing service.
    screensharing: Option<String>,
    /// Write ~/.claude.json so `claude` shows no first-run or trust dialogs (declared dirs and the git repos in them are trusted).
    claude_preseed: Option<bool>,
    /// A LaunchAgent that starts `tmux new-session -d -s herdr herdr` at login when it is not running.
    herdr_at_boot: Option<bool>,
    /// Turn on auto-login for the admin account from the password in `<secrets.prefix>/admin-password` (kcpassword; the password is not changed). Needs `secrets`.
    auto_login: Option<bool>,
    /// Privacy (TCC) grants written straight into the guest's TCC.db with sqlite3. Needs SIP off in the guest; skipped with a warning when it is on.
    tcc: Option<Vec<TccDecl>>,
    /// Chrome as a LaunchAgent with a persistent profile and a debugging port; Playwright MCP is registered against it.
    browser: Option<BrowserDecl>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct VmSecretsDecl {
    /// `gopass`.
    provider: Option<String>,
    /// Sub-store path, default `herdr-vm/<machine>`.
    prefix: Option<String>,
    /// Every secret this VM may read.
    names: Option<Vec<String>>,
    /// env var -> secret name (must be in `names`).
    env_vars: Option<Map<String>>,
    /// guest path -> secret name (must be in `names`).
    files: Option<Map<String>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct AndroidDecl {
    /// `host`: adb server on the Mac.
    emulator: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct MoshiDecl {
    /// Secret name (must be in secrets.names) holding the pairing token from the Moshi app.
    pair_token: String,
    /// Agents for `moshi-hook install --target`, default `[claude]`.
    hooks: Option<Vec<String>>,
    /// Run `moshi-hook host setup` so the phone can SSH and Mosh in.
    host_access: Option<bool>,
    /// Display name in Moshi, default the machine name.
    name: Option<String>,
    /// Host command (argv) that gets the one-time host link on stdin, for example a script that texts it to you.
    deliver: Option<Vec<String>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct MachineDecl {
    /// `tart`. At most 2 macOS machines per Mac.
    driver: Option<String>,
    /// `macos` (default) or `linux`. A Linux guest (for example `ghcr.io/cirruslabs/ubuntu:24.04`) is not counted in the two-macOS-VM cap and refuses macOS-only keys.
    os: Option<String>,
    image: String,
    cpu: Option<u32>,
    /// `24G` or `8192M`.
    #[schemars(regex(pattern = r"^[1-9][0-9]*[MG]$"))]
    memory: Option<String>,
    #[schemars(regex(pattern = r"^[1-9][0-9]*[MG]$"))]
    disk: Option<String>,
    /// `none` (default, headless), `vnc` (tart --vnc, macOS Screen Sharing) or `vnc-hypervisor` (tart --vnc-experimental: the hypervisor's display, no guest permissions, works before login; needed by `ui`).
    display: Option<String>,
    /// `nat` (default), `softnet` or `bridged:<interface>`, for example `bridged:en0`.
    network: Option<String>,
    /// Fixed host port (1024-65535, unique across machines) that `machine vnc-proxy` forwards to the live hypervisor VNC port. Needs `display: vnc-hypervisor`.
    #[schemars(range(min = 1024, max = 65535))]
    vnc_port: Option<u16>,
    /// share name -> host path, mounted at /Volumes/My Shared Files/<name> (macOS) or /mnt/<name> (Linux).
    dirs: Option<Map<String>>,
    provision: Option<Provision>,
    secrets: Option<VmSecretsDecl>,
    android: Option<AndroidDecl>,
    /// Moshi phone terminal: mosh, moshi-hook pairing, agent hooks and the daemon in the guest.
    moshi: Option<MoshiDecl>,
    /// Settings applied inside the VM after provision: hostname, admin password, ssh, screensharing, Claude pre-seed, herdr at boot.
    guest: Option<GuestDecl>,
    /// Named UI sequences driven from the host over VNC with OCR. Needs `display: vnc-hypervisor`.
    ui: Option<Map<UiSeqDecl>>,
    /// Account to run guest commands as over ssh (the Mac's key) whenever `tart exec` has no guest agent, so a VM from a bare install can be set up before the agent is there.
    ssh_user: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct UiSeqDecl {
    /// `once` (on `machine up`, until completed once), `always` (every `machine up`) or `manual` (default; only `machine ui`).
    run: Option<String>,
    /// Guest shell command: exit 0 means already done, skip the sequence.
    check: Option<String>,
    /// Run on `machine up` right after boot, before `tart exec` works (a fresh install: no guest agent, no ssh yet). `check` and `open` need exec and are not usable then.
    before_exec: Option<bool>,
    /// Each step is a map with one action and, for the text steps, optional `timeout`, `exact`, `nth`, `pick` and `not_text`. A `type_secret` must follow a `click_text` or a `wait_text` with `exact: true`.
    steps: Vec<UiStepDecl>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct UiStepDecl {
    /// A URL, bundle id or app path, opened in the guest with `open`.
    open: Option<String>,
    /// Wait until this text (case-insensitive substring, read by OCR) is on screen.
    wait_text: Option<String>,
    /// Wait for this text, then click its center.
    click_text: Option<String>,
    /// `enter`, `tab`, `esc`, `cmd+a`, ...
    key: Option<String>,
    /// A literal, non-secret text (printable ASCII).
    #[serde(rename = "type")]
    type_text: Option<String>,
    /// A name from `secrets.names`, typed from the Mac's gopass. Never logged.
    type_secret: Option<String>,
    /// `2s`, `500ms`, `1m`.
    wait: Option<String>,
    /// Sent with `moshi-hook notify` in the guest when moshi is declared, else printed.
    notify: Option<String>,
    /// Succeed as soon as any of these texts is on screen.
    expect_text_any: Option<Vec<String>>,
    /// Ask the human for a value (a 2FA code), with `into: <name>`; typed later with `type_var`.
    ask: Option<String>,
    /// With `ask`: the variable the answer is kept in (letters, digits, - and _).
    into: Option<String>,
    /// Type the value an earlier `ask` collected. Never logged.
    type_var: Option<String>,
    /// For the text steps and `ask`, default 60s.
    timeout: Option<String>,
    /// Text steps: the whole OCR line must equal the text (case-insensitive, trimmed), not just contain it.
    exact: Option<bool>,
    /// Text steps: use the n-th match in reading order (1 is the first). Not with `pick`.
    nth: Option<u32>,
    /// Text steps: which match when there are several: `first` (default), `last`, `lowest`, `highest` on screen.
    pick: Option<String>,
    /// Text steps: fail at once when this text is on screen.
    not_text: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Loop {
    agent: Option<String>,
    #[schemars(regex(pattern = r"^[1-9][0-9]*[mhd]$"))]
    every: Option<String>,
    skill: Option<String>,
    enabled: Option<bool>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Window {
    gap: Option<u32>,
    /// `day` or `quiet`.
    when: Option<String>,
    days: Option<Vec<u8>>,
    /// `[start, end]`, 0..24.
    hours: Option<Vec<u8>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Schedule {
    /// `interval` or `slots`.
    kind: Option<String>,
    /// `co-ceo` or `lead` (the lead agent), or the name of a declared agent.
    target: Option<String>,
    prompt: Option<String>,
    days: Option<Vec<u8>>,
    hours: Option<Vec<u8>>,
    skip_status: Option<Vec<String>>,
    enabled: Option<bool>,
    checkpoint: Option<String>,
    windows: Option<Vec<Window>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Rule {
    herdr: Option<Vec<String>>,
    state: Option<String>,
    output: Option<String>,
    /// Matches when the agent's tier in the budget state file is one of these.
    budget_tier: Option<Vec<String>>,
    /// `leave`, `restart`, `rearm`, `route_proposal` or `alert`.
    action: Option<String>,
    note: Option<String>,
    recheck_output: Option<String>,
    recheck_wait: Option<u32>,
    alert_key: Option<String>,
    alert_text: Option<String>,
    fail_alert_text: Option<String>,
    nudge_after: Option<u32>,
    decided_regex: Option<String>,
    decided_lines: Option<u32>,
    route_text: Option<String>,
    nudge_text: Option<String>,
    min_gap: Option<u32>,
    unless_state_changed: Option<Value>,
    prompt_suffix: Option<String>,
    cooldown: Option<u32>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Keepalive {
    notify_gap: u32,
    resume_prompt: String,
    coceo_names: Vec<String>,
    coceo_regex: String,
    login_tail_lines: u32,
    rearm_owns_idle: Option<bool>,
    /// `none`, `log` (default), `pause` or `stop`.
    disabled_action: Option<String>,
    disabled_stop_grace_min: Option<u32>,
    disabled_pause_prompt: Option<String>,
    rules: Option<Map<Rule>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Repo {
    /// Allowed only for repos listed in `HERDR_DECLARE_AUTO_MERGE_REPOS`.
    auto_merge: Option<bool>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Runtime {
    globals: Option<Map<Value>>,
    lead_alarm: Option<Map<Value>>,
    watchdog: Option<Map<Value>>,
    ledger: Option<Map<Value>>,
    relay: Option<Map<Value>>,
    rotate: Option<Map<Value>>,
    plans: Option<Map<Value>>,
    front_guard: Option<Map<Value>>,
    repos: Option<Map<Repo>>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct Tier {
    tools: Option<Vec<String>>,
    bash: Option<Vec<String>>,
    outside_cwd: Option<bool>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct ApprovalPolicyDecl {
    /// `recommended`.
    strategy: Option<String>,
    /// `off`, `shadow` or `live`.
    hooks: Option<String>,
    /// `off`, `shadow` or `live`.
    screen: Option<String>,
    tier0: Option<Tier>,
    tier2: Option<Tier>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct WorldDecl {
    cwd: String,
    worktree: Option<String>,
    bucket: Option<String>,
    skills: Option<Vec<String>>,
    subagents: Option<Vec<String>>,
    brain: Option<bool>,
    approvals: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct PluginDecl {
    id: Option<String>,
    min_herdr_version: Option<String>,
    path: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct KeyDecl {
    key: String,
    description: Option<String>,
}

#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
struct JobDecl {
    /// `pane` or `launchd`.
    runner: String,
    /// `60s`, `5m`, `1h`.
    #[schemars(regex(pattern = r"^[1-9][0-9]*[smhd]$"))]
    interval: Option<String>,
    command: Vec<String>,
    #[schemars(regex(pattern = r"^[1-9][0-9]*[smhd]$"))]
    timeout: Option<String>,
    env: Option<Map<String>>,
    label: Option<String>,
    bootstrap_only: Option<bool>,
    /// `messages` or `drive`; needs `runner: pane`.
    touches: Option<Vec<String>>,
}

/// Declarative herdr workspace: agent hierarchy, skills, loops, schedules, keepalive rules and
/// runtime plumbing.
#[derive(JsonSchema, Deserialize)]
#[serde(deny_unknown_fields)]
#[schemars(title = "herdr-declare manifest")]
#[allow(dead_code)]
struct ManifestSchema {
    /// Always 1.
    #[schemars(range(min = 1, max = 1))]
    version: u8,
    workspace: Option<Workspace>,
    defaults: Option<Defaults>,
    agents: Map<Agent>,
    /// skill name -> source dir holding SKILL.md.
    skills: Option<Map<String>>,
    loops: Option<Map<Loop>>,
    schedules: Option<Map<Schedule>>,
    keepalive: Option<Keepalive>,
    runtime: Runtime,
    /// subagent name -> source path of `<name>.md`, or `{source: path}`.
    subagents: Option<Map<SubagentSrc>>,
    approval_policies: Option<Map<ApprovalPolicyDecl>>,
    worlds: Option<Map<WorldDecl>>,
    plugin: Option<PluginDecl>,
    /// action (`plan apply open-world queue talk ask-here`) -> key binding.
    keys: Option<Map<KeyDecl>>,
    jobs: Option<Map<JobDecl>>,
    queue: Option<QueueDeclSchema>,
    /// Agent-to-agent inbox (docs/agent-intercom.md).
    intercom: Option<IntercomDeclSchema>,
    /// One status view per repo (docs/status.md).
    status: Option<StatusDeclSchema>,
    channels: Option<Map<Value>>,
    brain: Option<Map<Value>>,
    plugins: Option<Map<Value>>,
    /// Declared macOS VMs (docker-compose style).
    machines: Option<Map<MachineDecl>>,
}

/// The manifest JSON Schema.
pub fn json_schema() -> Value {
    let schema = schemars::schema_for!(ManifestSchema);
    let mut v = serde_json::to_value(&schema).unwrap_or(Value::Null);
    tidy(&mut v);
    if let Value::Object(o) = &mut v {
        o.insert("$id".into(), Value::String("herdr-declare.schema.json".into()));
    }
    v
}

/// Optional fields are plain (a YAML null never needs to validate); drop machine integer bounds.
fn tidy(v: &mut Value) {
    match v {
        Value::Object(o) => {
            if let Some(Value::Array(any)) = o.get("anyOf") {
                let non_null: Vec<Value> =
                    any.iter().filter(|x| x.get("type") != Some(&Value::String("null".into()))).cloned().collect();
                if non_null.len() == 1 && any.len() == 2 {
                    let one = non_null.into_iter().next().unwrap();
                    o.shift_remove("anyOf");
                    if let Value::Object(inner) = one {
                        for (k, x) in inner {
                            o.insert(k, x);
                        }
                    }
                }
            }
            if let Some(Value::String(f)) = o.get("format") {
                if f.starts_with("uint") || f.starts_with("int") {
                    o.shift_remove("format");
                }
            }
            if o.get("minimum") == Some(&Value::from(0)) && o.get("type") == Some(&Value::String("integer".into())) {
                o.shift_remove("minimum");
            }
            if o.get("type") == Some(&Value::from(vec!["string", "null"])) {
                o.insert("type".into(), "string".into());
            }
            for x in o.values_mut() {
                tidy(x);
            }
        }
        Value::Array(a) => a.iter_mut().for_each(tidy),
        _ => {}
    }
}
