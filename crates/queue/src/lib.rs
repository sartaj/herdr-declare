//! hd-queue: the owner queue. Agents push decisions, reviews and questions; the owner answers them in a herdr tab
//! (`queue tui`) and the answer is relayed back to the asking agent. The store is an append-only JSONL event log
//! (`push`, `answer`, `relay` events), so history is never rewritten.
mod app;
pub mod inbox;
mod relay;
mod stub;

pub use app::{popup, tui, App, Effect};
pub use inbox::{Delivery, InboxEntry, InboxStore, Intercom, Message};
pub use relay::{relay_pending, relay_pending_via, resolve_agent};
pub use stub::{log_dir, Entry, Stamp, StubQueue};

/// Kinds `push` accepts. Older logs may also hold `draft`; those lines still load.
pub const KINDS: [&str; 5] = ["decision", "review", "approval", "question", "fyi"];

use serde::{Deserialize, Serialize};

/// An item waiting for a decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    /// `decision`, `review`, `approval`, `question`, `fyi` (older logs: `draft`).
    pub kind: String,
    pub agent: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// Choices for `1`-`6` (a question's options).
    #[serde(default)]
    pub options: Vec<String>,
    pub ts: String,
    /// `high` or `normal` (empty on old lines, read as normal).
    #[serde(default)]
    pub priority: String,
    /// The asking agent's pane, when known.
    #[serde(default)]
    pub pane_id: Option<String>,
}

impl Item {
    pub fn is_high(&self) -> bool {
        self.priority == "high"
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewItem {
    pub kind: String,
    pub agent: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub priority: String,
    #[serde(default)]
    pub pane_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub agent: Option<String>,
}

/// An answer recorded for an item. `action` is `accept`, `ignore`, `choose:<n>`,
/// `edit:<text>` or `respond:<text>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub id: String,
    pub action: String,
    pub ts: String,
    /// Position in the backend, usable as the next cursor.
    pub cursor: String,
}

pub trait QueueClient {
    fn push(&self, i: &NewItem) -> anyhow::Result<String>;
    /// Open (unanswered) items, oldest first.
    fn list(&self, f: &Filter) -> anyhow::Result<Vec<Item>>;
    fn answer(&self, id: &str, action: &str) -> anyhow::Result<()>;
    /// Answers recorded after `cursor` (None = from the start).
    fn answers_since(&self, cursor: Option<&str>) -> anyhow::Result<Vec<Answer>>;
}

/// Five sample items for development against the stub.
pub fn sample_items() -> Vec<NewItem> {
    let n = |kind: &str, agent: &str, title: &str, body: &str, opts: &[&str]| NewItem {
        kind: kind.into(),
        agent: agent.into(),
        title: title.into(),
        body: body.into(),
        options: opts.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    vec![
        n("approval", "builder", "Bash: git push origin feature/x", "Tier 2: push. The agent wants to push 3 commits to feature/x.", &[]),
        n("question", "researcher", "Which list first?", "Two lists are ready. Pick the one to enrich first.", &["List A", "List B", "Both", "Skip this week"]),
        n("review", "writer", "Reply to an intro", "Thanks for the intro, happy to jump on a call Thursday.", &[]),
        n("approval", "web", "Edit: server/src/auth.rs", "Outside cwd. Edit adds a 12h session cookie path.", &[]),
        n("fyi", "data", "Refresh landed", "Nightly data refresh landed, no schema change.", &[]),
    ]
}
