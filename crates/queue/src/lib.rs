//! hd-queue: the approval/decision queue. The dash queue API does not exist yet, so the only
//! backend is `StubQueue`, an append-only JSONL log at `<log dir>/queue-stub.jsonl`.
mod app;
mod stub;

pub use app::{popup, App, Effect};
pub use stub::{log_dir, StubQueue};

use serde::{Deserialize, Serialize};

/// An item waiting for a decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    /// `approval`, `question`, `draft`, `fyi`.
    pub kind: String,
    pub agent: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// Choices for `1`-`6` (a question's options).
    #[serde(default)]
    pub options: Vec<String>,
    pub ts: String,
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
    };
    vec![
        n("approval", "builder", "Bash: git push origin feature/x", "Tier 2: push. The agent wants to push 3 commits to feature/x.", &[]),
        n("question", "researcher", "Which list first?", "Two lists are ready. Pick the one to enrich first.", &["List A", "List B", "Both", "Skip this week"]),
        n("draft", "writer", "Reply to an intro", "Thanks for the intro, happy to jump on a call Thursday.", &[]),
        n("approval", "web", "Edit: server/src/auth.rs", "Outside cwd. Edit adds a 12h session cookie path.", &[]),
        n("fyi", "data", "Refresh landed", "Nightly data refresh landed, no schema change.", &[]),
    ]
}
