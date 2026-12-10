//! Typed view of a validated manifest, including the Phase 0 keys.
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::manifest::{validate_manifest, DECLARED_DIR};
use crate::node::{Key, Node, NodeKind};
use crate::{load_doc, repo_root_of, ConfigError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Off,
    Shadow,
    Live,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TierRules {
    pub tools: Vec<String>,
    pub bash: Vec<String>,
    pub outside_cwd: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct ApprovalPolicy {
    pub name: String,
    pub hooks: Mode,
    pub screen: Mode,
    pub tier0: TierRules,
    pub tier2: TierRules,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentDecl {
    pub name: String,
    pub reports_to: Option<String>,
    pub builtin: bool,
    /// `all` or the name of an approval policy.
    pub approvals: Option<String>,
    pub skills: Vec<String>,
    pub subagents: Vec<String>,
    pub renamed_from: Vec<String>,
    pub merged_from: Vec<String>,
    /// The declared VM this agent runs in (reconciled by that VM's own herdr), or None for the host.
    pub machine: Option<String>,
    /// The agent's manifest block as JSON.
    pub spec: Value,
}

#[derive(Clone, Debug, Serialize)]
pub struct World {
    pub name: String,
    pub cwd: String,
    pub worktree: Option<String>,
    pub bucket: Option<String>,
    pub skills: Vec<String>,
    pub subagents: Vec<String>,
    pub brain: bool,
    pub approvals: Option<String>,
}

/// The `queue:` block. A missing block means disabled with the default path.
#[derive(Clone, Debug, Serialize)]
pub struct QueueDecl {
    pub enabled: bool,
    /// The JSONL log: `HERDR_DECLARE_QUEUE`, else the declared path, else `.herdr-declared/queue.jsonl` under the repo.
    pub path: PathBuf,
    /// `(workspace label, tab label)` of the tab that runs `queue tui`.
    pub tab: Option<(String, String)>,
    /// Show a herdr notification for a new high-priority item.
    pub notify: bool,
    /// The agent that relays items to the owner (Claude's question UI). `push` wakes it with a one-line prompt.
    pub agent: Option<String>,
    /// Command and arguments run (detached) once per pushed item, the item's JSON on stdin.
    pub on_push: Vec<String>,
}

/// The `status:` block (one status view per repo). Paths are resolved against the repo root.
#[derive(Clone, Debug, Serialize)]
pub struct StatusDecl {
    pub milestones: Option<PathBuf>,
    pub daily_dir: Option<PathBuf>,
    /// Where `status --write` and `status tick` put `index.html` and `status.md`.
    pub out: Option<PathBuf>,
    pub url: Option<String>,
    /// Command and arguments run once per blocked transition, the message on stdin.
    pub notify: Vec<String>,
    /// agent name -> state file whose `## Blocked` section explains a block.
    pub state_files: Vec<(String, PathBuf)>,
}

/// The inbox log override: `HERDR_DECLARE_INBOX`, else the old name `HERDR_DECLARE_MAIL`.
pub fn inbox_env() -> Option<String> {
    ["HERDR_DECLARE_INBOX", "HERDR_DECLARE_MAIL"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// Backward compatibility: an `inbox.jsonl` that does not exist yet, next to a `mail.jsonl` that does, means the
/// log was written before the rename, so keep using it.
pub fn legacy_mail_log(path: PathBuf) -> PathBuf {
    if path.file_name().is_some_and(|f| f == "inbox.jsonl") && !path.exists() {
        let old = path.with_file_name("mail.jsonl");
        if old.is_file() {
            return old;
        }
    }
    path
}

/// The `intercom:` block (agent-to-agent messages). A missing block means disabled with the default path.
#[derive(Clone, Debug, Serialize)]
pub struct IntercomDecl {
    pub enabled: bool,
    /// The JSONL log: `HERDR_DECLARE_INBOX` (else the old `HERDR_DECLARE_MAIL`), else the declared path, else
    /// `.herdr-declared/inbox.jsonl` under the repo. An `inbox.jsonl` that does not exist falls back to a sibling `mail.jsonl` that does.
    pub path: PathBuf,
    /// Agents a human types into (the chief of staff). Inbox messages never type into them; their hooks deliver it.
    pub front: Vec<String>,
    /// The agent that takes messages other agents address to a front agent, and sends the front agent only digests.
    pub liaison: Option<String>,
    /// Senders whose messages to a front agent skips the liaison (the owner's channels: `queue`, `imessage`).
    pub direct: Vec<String>,
    /// herdr notification when a message for a front agent finds no hook waiter.
    pub notify: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeyBinding {
    pub action: String,
    pub key: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    pub runner: String,
    pub interval: Option<String>,
    pub command: Vec<String>,
    pub timeout: Option<String>,
    pub env: IndexMap<String, String>,
    pub label: Option<String>,
    pub bootstrap_only: bool,
    pub touches: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PluginDecl {
    pub id: Option<String>,
    pub min_herdr_version: Option<String>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct VmProvision {
    pub brew: Vec<String>,
    pub npm: Vec<String>,
    pub run: Vec<String>,
    pub herdr: bool,
    /// Homebrew casks (`brew install --cask`).
    pub casks: Vec<String>,
    /// Install Homebrew first (a bare install has none), before the brew, cask and npm steps.
    pub homebrew: bool,
    /// Debian packages (`os: linux` only), installed with `apt-get install`.
    pub apt: Vec<String>,
}

/// One `guest.tcc` entry: privacy grants for a client (bundle id or absolute path).
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VmTcc {
    pub client: String,
    pub services: Vec<String>,
    /// AppleEvents only: the app the client may script, `com.apple.systemevents` by default.
    pub target: Option<String>,
}

/// `guest.browser`: Chrome with a persistent profile and a CDP port, started at login.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VmBrowser {
    pub app: String,
    /// Guest path of the user-data dir.
    pub profile: String,
    pub cdp_port: u16,
    /// (site, user secret, password secret)
    pub logins: Vec<(String, String, String)>,
}

/// The `guest:` block: settings applied inside the VM after provision, each an idempotent stage.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct VmGuest {
    pub hostname: Option<String>,
    /// `admin_password: rotate`.
    pub admin_password_rotate: bool,
    /// `ssh: key_only`.
    pub ssh_key_only: bool,
    /// Host path of the public key to install; `~/.ssh/id_ed25519.pub` when unset.
    pub ssh_pubkey: Option<String>,
    /// `screensharing: off`.
    pub screensharing_off: bool,
    pub claude_preseed: bool,
    pub herdr_at_boot: bool,
    /// `auto_login: true`: /etc/kcpassword and autoLoginUser from the password in `<prefix>/admin-password`.
    pub auto_login: bool,
    pub tcc: Vec<VmTcc>,
    pub browser: Option<VmBrowser>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VmSecrets {
    pub provider: String,
    /// Store path of the VM's sub-store, `herdr-vm/<machine>` by default.
    pub prefix: String,
    pub names: Vec<String>,
    /// env var -> secret name.
    pub env_vars: IndexMap<String, String>,
    /// guest file path -> secret name.
    pub files: IndexMap<String, String>,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VmMoshi {
    /// Secret name (listed in secrets.names) with the Moshi pairing token.
    pub pair_token: String,
    /// `moshi-hook install --target` values.
    pub hooks: Vec<String>,
    /// Run `moshi-hook host setup` (SSH/Mosh access from the phone).
    pub host_access: bool,
    /// Display name in Moshi; the machine name by default.
    pub name: String,
    /// Host command that gets the one-time host link on stdin (for example a script that texts it to the owner).
    pub deliver: Vec<String>,
}

/// A declared VM. Not `Machine`: that is the host the manifest loads on.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct VmDecl {
    pub name: String,
    pub driver: String,
    /// `macos` (default) or `linux`.
    pub os: String,
    pub image: String,
    pub cpu: Option<u32>,
    pub memory_mb: Option<u64>,
    pub disk_gb: Option<u64>,
    /// `vnc` (tart --vnc), `vnc-hypervisor` (tart --vnc-experimental, driven by `ui`) or `none` (headless).
    pub display: String,
    /// `nat` (default), `softnet` or `bridged:<interface>`.
    pub network: String,
    /// Fixed host port that forwards to the VM's hypervisor VNC display (`machine vnc-proxy`); needs `display: vnc-hypervisor`.
    pub vnc_port: Option<u16>,
    /// share name -> host path (`~` expanded by the consumer).
    pub dirs: IndexMap<String, String>,
    pub provision: VmProvision,
    pub secrets: Option<VmSecrets>,
    pub moshi: Option<VmMoshi>,
    pub guest: Option<VmGuest>,
    /// Named UI sequences, in manifest order (needs `display: vnc-hypervisor`).
    pub ui: Vec<hd_machine::ui::Sequence>,
    /// Account to run guest commands as over ssh (key from the Mac) while `tart exec` has no guest agent.
    pub ssh_user: Option<String>,
    pub android_host_emulator: bool,
}

impl VmDecl {
    pub fn is_linux(&self) -> bool {
        self.os == "linux"
    }

    /// The `guest:` block, or on a Linux machine with shared dirs an empty one: the dirs still need mounting.
    pub fn effective_guest(&self) -> Option<VmGuest> {
        match &self.guest {
            Some(g) => Some(g.clone()),
            None if self.is_linux() && !self.dirs.is_empty() => Some(VmGuest::default()),
            None => None,
        }
    }
}

/// `24G` / `8192M` in MB.
fn size_mb(s: &str) -> Option<u64> {
    let n: u64 = s.get(..s.len().checked_sub(1)?)?.parse().ok()?;
    match s.chars().last()? {
        'G' => Some(n * 1024),
        'M' => Some(n),
        _ => None,
    }
}

fn str_map(n: Option<&Node>) -> IndexMap<String, String> {
    n.and_then(|n| n.as_map())
        .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.py_str(), v.to_string()))).collect())
        .unwrap_or_default()
}

/// A parsed, validated manifest.
#[derive(Clone, Debug)]
pub struct Manifest {
    pub path: PathBuf,
    pub root: PathBuf,
    pub doc: Node,
}

fn strs(n: Option<&Node>) -> Vec<String> {
    n.and_then(|n| n.as_seq()).map(|s| s.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default()
}
fn opt_str(n: Option<&Node>) -> Option<String> {
    n.and_then(|n| n.as_str()).map(String::from)
}
fn mode(n: Option<&Node>) -> Mode {
    match n.map(|n| &n.kind) {
        Some(NodeKind::Str(s)) if s == "shadow" => Mode::Shadow,
        Some(NodeKind::Str(s)) if s == "live" => Mode::Live,
        _ => Mode::Off,
    }
}
fn tier(n: Option<&Node>) -> TierRules {
    TierRules {
        tools: strs(n.and_then(|t| t.get("tools"))),
        bash: strs(n.and_then(|t| t.get("bash"))),
        outside_cwd: n.and_then(|t| t.get("outside_cwd")).and_then(|b| b.as_bool()).unwrap_or(false),
    }
}

impl Manifest {
    fn map(&self, k: &str) -> Vec<(String, &Node)> {
        self.doc
            .get(k)
            .and_then(|n| n.as_map())
            .map(|m| m.iter().map(|(k, v)| (k.py_str(), v)).collect())
            .unwrap_or_default()
    }

    /// `{agent name: reports_to, or None for the root}`, in manifest order.
    pub fn hierarchy(&self) -> IndexMap<String, Option<String>> {
        self.map("agents")
            .into_iter()
            .filter(|(_, s)| s.get("machine").is_none())
            .map(|(n, s)| (n, opt_str(s.get("reports_to"))))
            .collect()
    }

    /// `{skill name: absolute source dir}`.
    pub fn declared_skills(&self) -> IndexMap<String, PathBuf> {
        self.map("skills").into_iter().filter_map(|(n, r)| r.as_str().map(|r| (n, self.root.join(r)))).collect()
    }

    /// `{subagent name: absolute source file}`.
    pub fn subagents(&self) -> IndexMap<String, PathBuf> {
        self.map("subagents")
            .into_iter()
            .filter_map(|(n, r)| r.as_str().or_else(|| r.get("source").and_then(|s| s.as_str())).map(|r| (n, self.root.join(r))))
            .collect()
    }

    pub fn agents(&self) -> Vec<AgentDecl> {
        self.map("agents")
            .into_iter()
            .map(|(name, s)| AgentDecl {
                name,
                reports_to: opt_str(s.get("reports_to")),
                builtin: s.get("builtin").and_then(|b| b.as_bool()) == Some(true),
                approvals: s.get("approvals").and_then(|a| a.as_str()).map(String::from),
                skills: strs(s.get("skills")),
                subagents: strs(s.get("subagents")),
                renamed_from: strs(s.get("renamed_from")),
                merged_from: strs(s.get("merged_from")),
                machine: opt_str(s.get("machine")),
                spec: s.to_value(),
            })
            .collect()
    }

    /// Declared policies; `all` is the built-in alias of a standard policy (`screen: live, hooks: off`).
    pub fn approval_policies(&self) -> IndexMap<String, ApprovalPolicy> {
        self.map("approval_policies")
            .into_iter()
            .map(|(name, s)| {
                (
                    name.clone(),
                    ApprovalPolicy {
                        name,
                        hooks: mode(s.get("hooks")),
                        screen: mode(s.get("screen")),
                        tier0: tier(s.get("tier0")),
                        tier2: tier(s.get("tier2")),
                    },
                )
            })
            .collect()
    }

    pub fn policy_for(&self, approvals: &str) -> Option<ApprovalPolicy> {
        if approvals == "all" {
            return Some(ApprovalPolicy {
                name: "all".into(),
                hooks: Mode::Off,
                screen: Mode::Live,
                tier0: TierRules::default(),
                tier2: TierRules::default(),
            });
        }
        self.approval_policies().shift_remove(approvals)
    }

    pub fn worlds(&self) -> Vec<World> {
        self.map("worlds")
            .into_iter()
            .map(|(name, s)| World {
                name,
                cwd: opt_str(s.get("cwd")).unwrap_or_default(),
                worktree: opt_str(s.get("worktree")),
                bucket: opt_str(s.get("bucket")),
                skills: strs(s.get("skills")),
                subagents: strs(s.get("subagents")),
                brain: s.get("brain").and_then(|b| b.as_bool()).unwrap_or(false),
                approvals: opt_str(s.get("approvals")),
            })
            .collect()
    }

    pub fn keys(&self) -> Vec<KeyBinding> {
        self.map("keys")
            .into_iter()
            .map(|(action, s)| KeyBinding {
                action,
                key: opt_str(s.get("key")).unwrap_or_default(),
                description: opt_str(s.get("description")),
            })
            .collect()
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.map("jobs")
            .into_iter()
            .map(|(id, s)| Job {
                id,
                runner: opt_str(s.get("runner")).unwrap_or_default(),
                interval: opt_str(s.get("interval")),
                command: strs(s.get("command")),
                timeout: opt_str(s.get("timeout")),
                env: s
                    .get("env")
                    .and_then(|e| e.as_map())
                    .map(|m| m.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.py_str(), v.to_string()))).collect())
                    .unwrap_or_default(),
                label: opt_str(s.get("label")),
                bootstrap_only: s.get("bootstrap_only").and_then(|b| b.as_bool()).unwrap_or(false),
                touches: strs(s.get("touches")),
            })
            .collect()
    }

    /// Declared VMs, in manifest order.
    pub fn machines(&self) -> Vec<VmDecl> {
        self.map("machines")
            .into_iter()
            .map(|(name, s)| {
                let p = s.get("provision");
                VmDecl {
                    driver: opt_str(s.get("driver")).unwrap_or_else(|| "tart".into()),
                    os: opt_str(s.get("os")).unwrap_or_else(|| "macos".into()),
                    image: opt_str(s.get("image")).unwrap_or_default(),
                    cpu: s.get("cpu").and_then(|c| c.as_i64()).map(|c| c as u32),
                    memory_mb: opt_str(s.get("memory")).and_then(|m| size_mb(&m)),
                    disk_gb: opt_str(s.get("disk")).and_then(|m| size_mb(&m)).map(|mb| mb.div_ceil(1024)),
                    display: opt_str(s.get("display")).unwrap_or_else(|| "none".into()),
                    network: opt_str(s.get("network")).unwrap_or_else(|| "nat".into()),
                    vnc_port: s.get("vnc_port").and_then(|p| p.as_i64()).map(|p| p as u16),
                    dirs: str_map(s.get("dirs")),
                    provision: VmProvision {
                        brew: strs(p.and_then(|p| p.get("brew"))),
                        npm: strs(p.and_then(|p| p.get("npm"))),
                        run: strs(p.and_then(|p| p.get("run"))),
                        herdr: p.and_then(|p| p.get("herdr")).and_then(|b| b.as_bool()).unwrap_or(false),
                        casks: strs(p.and_then(|p| p.get("casks"))),
                        homebrew: p.and_then(|p| p.get("homebrew")).and_then(|b| b.as_bool()).unwrap_or(false),
                        apt: strs(p.and_then(|p| p.get("apt"))),
                    },
                    secrets: s.get("secrets").filter(|x| x.is_map()).map(|x| VmSecrets {
                        provider: opt_str(x.get("provider")).unwrap_or_else(|| "gopass".into()),
                        prefix: opt_str(x.get("prefix")).unwrap_or_else(|| format!("herdr-vm/{name}")),
                        names: strs(x.get("names")),
                        env_vars: str_map(x.get("env_vars")),
                        files: str_map(x.get("files")),
                    }),
                    moshi: s.get("moshi").filter(|x| x.is_map()).map(|x| {
                        let hooks = strs(x.get("hooks"));
                        VmMoshi {
                            pair_token: opt_str(x.get("pair_token")).unwrap_or_default(),
                            hooks: if hooks.is_empty() { vec!["claude".into()] } else { hooks },
                            host_access: x.get("host_access").and_then(|b| b.as_bool()).unwrap_or(false),
                            name: opt_str(x.get("name")).unwrap_or_else(|| name.clone()),
                            deliver: strs(x.get("deliver")),
                        }
                    }),
                    guest: s.get("guest").filter(|x| x.is_map()).map(|x| VmGuest {
                        hostname: opt_str(x.get("hostname")),
                        admin_password_rotate: opt_str(x.get("admin_password")).as_deref() == Some("rotate"),
                        ssh_key_only: opt_str(x.get("ssh")).as_deref() == Some("key_only"),
                        ssh_pubkey: opt_str(x.get("ssh_pubkey")),
                        screensharing_off: opt_str(x.get("screensharing")).as_deref() == Some("off") || x.get("screensharing").and_then(|b| b.as_bool()) == Some(false),
                        claude_preseed: x.get("claude_preseed").and_then(|b| b.as_bool()).unwrap_or(false),
                        herdr_at_boot: x.get("herdr_at_boot").and_then(|b| b.as_bool()).unwrap_or(false),
                        auto_login: x.get("auto_login").and_then(|b| b.as_bool()).unwrap_or(false),
                        browser: x.get("browser").filter(|b| b.is_map()).map(|b| VmBrowser {
                            app: opt_str(b.get("app")).unwrap_or_default(),
                            profile: opt_str(b.get("profile")).unwrap_or_else(|| "~/.herdr-vm/chrome-profile".into()),
                            cdp_port: b.get("cdp_port").and_then(|p| p.as_i64()).map(|p| p as u16).unwrap_or(9222),
                            logins: b.get("logins").and_then(|l| l.as_seq()).map(|l| l.iter().map(|i| (opt_str(i.get("site")).unwrap_or_default(), opt_str(i.get("user")).unwrap_or_default(), opt_str(i.get("password")).unwrap_or_default())).collect()).unwrap_or_default(),
                        }),
                        tcc: x.get("tcc").and_then(|t| t.as_seq()).map(|t| t.iter().map(|e| VmTcc {
                            client: opt_str(e.get("client")).unwrap_or_default(),
                            services: strs(e.get("services")),
                            target: opt_str(e.get("target")),
                        }).collect()).unwrap_or_default(),
                    }),
                    // validated on load; the same parser, with the declared secret names, so no step is dropped
                    ui: s.get("ui").map(|u| crate::ui::parse("", u, s.get("secrets").filter(|x| x.is_map()).map(|x| strs(x.get("names"))).as_deref()).0).unwrap_or_default(),
                    ssh_user: opt_str(s.get("ssh_user")),
                    android_host_emulator: s.get("android").and_then(|a| a.get("emulator")).and_then(|e| e.as_str()) == Some("host"),
                    name,
                }
            })
            .collect()
    }

    pub fn plugin(&self) -> Option<PluginDecl> {
        self.doc.get("plugin").filter(|p| p.is_map()).map(|p| PluginDecl {
            id: opt_str(p.get("id")),
            min_herdr_version: opt_str(p.get("min_herdr_version")),
            path: opt_str(p.get("path")),
        })
    }

    pub fn queue(&self) -> QueueDecl {
        let q = self.doc.get("queue").filter(|q| q.is_map());
        let env_path = std::env::var("HERDR_DECLARE_QUEUE").ok().filter(|v| !v.is_empty());
        let path = match env_path.or_else(|| opt_str(q.and_then(|q| q.get("path")))) {
            Some(p) => {
                let p = PathBuf::from(crate::expand_user(&p));
                if p.is_absolute() { p } else { self.root.join(p) }
            }
            None => self.root.join(DECLARED_DIR).join("queue.jsonl"),
        };
        let tab = q.and_then(|q| q.get("tab")).filter(|t| t.is_map()).and_then(|t| {
            Some((opt_str(t.get("workspace"))?, opt_str(t.get("name"))?))
        });
        QueueDecl {
            enabled: q.is_some_and(|q| q.get("enabled").and_then(|b| b.as_bool()).unwrap_or(true)),
            path,
            tab,
            notify: q.and_then(|q| q.get("notify")).and_then(|b| b.as_bool()).unwrap_or(false),
            agent: q.and_then(|q| opt_str(q.get("agent"))).filter(|a| !a.is_empty()),
            on_push: strs(q.and_then(|q| q.get("on_push"))),
        }
    }

    /// The `status:` block, or None when the manifest has none.
    pub fn status(&self) -> Option<StatusDecl> {
        let m = self.doc.get("status").filter(|q| q.is_map())?;
        let path = |k: &str| {
            opt_str(m.get(k)).map(|p| {
                let p = PathBuf::from(crate::expand_user(&p));
                if p.is_absolute() { p } else { self.root.join(p) }
            })
        };
        let state_files = m
            .get("state_files")
            .and_then(|s| s.as_map())
            .map(|sm| {
                sm.iter()
                    .filter_map(|(k, v)| {
                        let p = PathBuf::from(crate::expand_user(v.as_str()?));
                        Some((k.as_str()?.to_string(), if p.is_absolute() { p } else { self.root.join(p) }))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(StatusDecl {
            milestones: path("milestones"),
            daily_dir: path("daily_dir"),
            out: path("out"),
            url: opt_str(m.get("url")),
            notify: strs(m.get("notify")),
            state_files,
        })
    }

    pub fn intercom(&self) -> IntercomDecl {
        let m = self.doc.get("intercom").filter(|q| q.is_map());
        let env_path = inbox_env();
        let path = match env_path.or_else(|| opt_str(m.and_then(|q| q.get("path")))) {
            Some(p) => {
                let p = PathBuf::from(crate::expand_user(&p));
                if p.is_absolute() { p } else { self.root.join(p) }
            }
            None => self.root.join(DECLARED_DIR).join("inbox.jsonl"),
        };
        let path = legacy_mail_log(path);
        let list = |k: &str| -> Vec<String> {
            m.and_then(|q| q.get(k))
                .and_then(|v| v.as_seq())
                .map(|items| items.iter().filter_map(|i| i.as_str().map(String::from)).filter(|i| !i.is_empty()).collect())
                .unwrap_or_default()
        };
        IntercomDecl {
            enabled: m.is_some_and(|q| q.get("enabled").and_then(|b| b.as_bool()).unwrap_or(true)),
            path,
            front: list("front"),
            liaison: m.and_then(|q| opt_str(q.get("liaison"))).filter(|a| !a.is_empty()),
            direct: list("direct"),
            notify: m.and_then(|q| q.get("notify")).and_then(|b| b.as_bool()).unwrap_or(false),
        }
    }

    /// Free-form maps kept as JSON: `queue`, `channels`, `brain`, `plugins`.
    pub fn free_map(&self, key: &str) -> Option<Value> {
        self.doc.get(key).map(Node::to_value)
    }

    pub fn declared_dir(&self) -> PathBuf {
        self.root.join(DECLARED_DIR)
    }
}

/// The parsed, validated manifest. Errors list every problem, one per line.
pub fn read_manifest(path: &Path) -> Result<Manifest, ConfigError> {
    let doc = load_doc(path)?;
    let root = repo_root_of(path);
    let errs = validate_manifest(&doc, &root);
    if !errs.is_empty() {
        return Err(ConfigError(errs.join("\n")));
    }
    Ok(Manifest { path: path.to_path_buf(), root, doc })
}

#[allow(dead_code)]
fn _unused(_: &Key) {}
