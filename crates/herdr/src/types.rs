//! Request/response types mirroring `herdr api schema --json` (protocol 22). Every field is an
//! `Option`/defaulted except the ones the schema marks `required`. Unknown fields are ignored.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentStatus {
    Idle,
    Working,
    Blocked,
    Done,
    #[serde(other)]
    Unknown,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Unknown => "unknown",
        }
    }
}

impl std::fmt::Display for AgentStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentSessionInfo {
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub value: String,
}

/// `AgentInfo`. Required by the schema: agent_status, focused, pane_id, revision, tab_id,
/// terminal_id, workspace_id. `state_change_seq` bumps on every status transition (F6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub agent_status: AgentStatus,
    pub focused: bool,
    pub pane_id: String,
    pub revision: u64,
    pub tab_id: String,
    pub terminal_id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub agent_session: Option<AgentSessionInfo>,
    #[serde(default)]
    pub completion_seq: Option<u64>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub display_agent: Option<String>,
    #[serde(default)]
    pub foreground_cwd: Option<String>,
    #[serde(default)]
    pub interactive_ready: bool,
    #[serde(default)]
    pub launch_pending: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub screen_detection_skipped: bool,
    #[serde(default)]
    pub state_change_seq: u64,
    #[serde(default)]
    pub state_labels: Map<String, Value>,
    #[serde(default)]
    pub terminal_title: Option<String>,
    #[serde(default)]
    pub terminal_title_stripped: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tokens: Map<String, Value>,
}

/// `PaneInfo`. Its `revision` moves with metadata reports, ours included (F6).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaneInfo {
    pub agent_status: AgentStatus,
    pub focused: bool,
    pub pane_id: String,
    pub revision: u64,
    pub tab_id: String,
    pub terminal_id: String,
    pub workspace_id: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub agent_session: Option<AgentSessionInfo>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub display_agent: Option<String>,
    #[serde(default)]
    pub foreground_cwd: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub restore_error: Option<String>,
    #[serde(default)]
    pub scroll: Option<Value>,
    #[serde(default)]
    pub state_labels: Map<String, Value>,
    #[serde(default)]
    pub terminal_title: Option<String>,
    #[serde(default)]
    pub terminal_title_stripped: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tokens: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TabInfo {
    pub tab_id: String,
    pub workspace_id: String,
    pub label: String,
    pub number: u64,
    pub pane_count: u64,
    pub focused: bool,
    pub agent_status: AgentStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    pub active_tab_id: String,
    pub label: String,
    pub number: u64,
    pub pane_count: u64,
    pub tab_count: u64,
    pub focused: bool,
    pub agent_status: AgentStatus,
    #[serde(default)]
    pub tokens: Map<String, Value>,
    /// `{checkout_path, is_linked_worktree, repo_key, repo_name, repo_root}` or null.
    #[serde(default)]
    pub worktree: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionSnapshot {
    #[serde(default)]
    pub agents: Vec<AgentInfo>,
    #[serde(default)]
    pub panes: Vec<PaneInfo>,
    #[serde(default)]
    pub tabs: Vec<TabInfo>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceInfo>,
    #[serde(default)]
    pub layouts: Vec<Value>,
    #[serde(default)]
    pub focused_pane_id: Option<String>,
    #[serde(default)]
    pub focused_tab_id: Option<String>,
    #[serde(default)]
    pub focused_workspace_id: Option<String>,
    #[serde(default)]
    pub protocol: u64,
    #[serde(default)]
    pub version: String,
}

/// `PaneReadResult` (the `read` member of a `pane_read` result; agent.read returns the same).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PaneRead {
    #[serde(default)]
    pub pane_id: String,
    #[serde(default)]
    pub workspace_id: String,
    #[serde(default)]
    pub tab_id: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub truncated: bool,
}

/// Params of `pane.report_metadata`. Only set fields are sent. `seq` must grow: herdr drops a
/// seq at or below the last accepted one per source (use epoch milliseconds).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MetadataReport {
    pub pane_id: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_to_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub state_labels: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub tokens: Map<String, Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_state_labels: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_title: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clear_display_agent: bool,
}

/// `server.reload_config` result: status is `applied`, `partial` or `failed`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigReload {
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub diagnostics: Vec<Value>,
}

/// Params of `plugin.pane.open`. `extra` is merged into the params last (direction, height,
/// width, placement, env, cwd, focus, target_pane_id, workspace_id).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginPaneOpen {
    pub plugin_id: String,
    pub entrypoint: String,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub extra: Map<String, Value>,
}

/// One entry of `events.subscribe`. Build with the constructors; `pane.agent_status_changed`
/// needs a `pane_id` (F4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_status: Option<AgentStatus>,
}

impl Subscription {
    /// Unfiltered subscription, e.g. `Subscription::new("pane.created")`.
    pub fn new(kind: &str) -> Self {
        Self { kind: kind.to_string(), pane_id: None, agent_status: None }
    }

    /// `pane.agent_status_changed` for one pane, any status.
    pub fn agent_status_changed(pane_id: &str) -> Self {
        Self { kind: "pane.agent_status_changed".into(), pane_id: Some(pane_id.to_string()), agent_status: None }
    }

    pub fn with_status(mut self, status: AgentStatus) -> Self {
        self.agent_status = Some(status);
        self
    }
}
