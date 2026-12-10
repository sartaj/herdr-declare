//! `queue`: push, list, answer, status and the full-pane app. The store is the JSONL log of the manifest's `queue:`
//! block (or `HERDR_DECLARE_QUEUE`); nothing here needs herdr except identity lookup, relay and notifications.
use clap::Subcommand;
use hd_herdr::Client;
use hd_manifest as hm;
use hd_queue::{Entry, NewItem, QueueClient, StubQueue, KINDS};
use serde_json::{json, Value};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum QueueCmd {
    /// Ask the owner something. Prints the item id (Q<n>) and returns at once
    Push {
        #[arg(long, value_parser = KINDS)]
        kind: String,
        /// Asking agent (default: HERDR_AGENT, else the agent in this pane)
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: Option<String>,
        /// A choice (repeat for more, up to 6)
        #[arg(long = "option")]
        options: Vec<String>,
        #[arg(long, default_value = "normal", value_parser = ["high", "normal"])]
        priority: String,
    },
    /// Open items (--all: answered ones too)
    List {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        all: bool,
    },
    /// Answer an item: accept, ignore, choose:N or respond:TEXT
    Answer { id: String, action: String },
    /// Show one item and what happened to it
    Status {
        id: String,
        #[arg(long)]
        json: bool,
    },
    /// The queue as a full-pane app (reloads live, relays answers when no runner does)
    Tui,
    /// Deliver answered items to their agents (those idle now); the rest stay pending. For a timer when no runner runs
    Relay,
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("queue: {msg}");
    ExitCode::from(1)
}

/// The declared queue, or the defaults when the manifest cannot be read.
pub fn decl() -> hm::QueueDecl {
    match hm::read_manifest(&hm::config_path(None)) {
        Ok(m) => m.queue(),
        Err(_) => {
            let root = hm::repo_root();
            let path = std::env::var("HERDR_DECLARE_QUEUE")
                .ok()
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| root.join(hm::DECLARED_DIR).join("queue.jsonl"));
            hm::QueueDecl { enabled: false, path, tab: None, notify: false, agent: None, on_push: Vec::new() }
        }
    }
}

pub fn store() -> StubQueue {
    StubQueue::at(decl().path)
}

pub fn entry_json(e: &Entry) -> Value {
    let i = &e.item;
    json!({
        "id": i.id, "kind": i.kind, "agent": i.agent, "title": i.title, "body": i.body, "options": i.options,
        "priority": if i.priority.is_empty() { "normal" } else { i.priority.as_str() }, "ts": i.ts,
        "status": e.status(), "answer": e.answer.as_ref().map(|a| a.0.clone()),
        "answered_at": e.answer.as_ref().map(|a| a.1.clone()), "relayed_at": e.relayed_at,
    })
}

/// Push an item; the shared path of the CLI and the MCP tool. Returns the id.
pub fn push(n: NewItem, agent: Option<&str>) -> Result<String, String> {
    let mut n = n;
    if !KINDS.contains(&n.kind.as_str()) {
        return Err(format!("kind must be one of {}", KINDS.join(", ")));
    }
    if n.options.len() > 6 {
        return Err("at most 6 options".into());
    }
    if n.title.trim().is_empty() {
        return Err("title is required".into());
    }
    let client = Client::new();
    let (name, pane) = hd_queue::resolve_agent(agent, &client)
        .ok_or("cannot tell which agent is asking: pass --agent, or run inside a herdr pane (HERDR_AGENT / HERDR_PANE_ID)")?;
    n.agent = name;
    n.pane_id = pane;
    let d = decl();
    let q = StubQueue::at(&d.path);
    let id = q.push(&n).map_err(|e| e.to_string())?;
    if !d.on_push.is_empty()
        && let Some(e) = q.get(&id)
    {
        crate::on_push::on_new_item(&d.on_push, &id, entry_json(&e));
    }
    if d.notify && n.priority == "high" {
        let _ = client.notification_show(&format!("queue {id}: {}", n.agent), Some(&n.title));
    }
    if let Some(relay) = d.agent.as_deref().filter(|r| *r != n.agent) {
        wake_relay_agent(&client, relay, &id, &n);
    }
    Ok(id)
}

/// Tell the relay agent a new item is waiting, only when it is idle or done: a busy one (asking the owner right now)
/// re-reads the open items after each answer, so nothing is lost by skipping.
fn wake_relay_agent(client: &Client, relay: &str, id: &str, n: &NewItem) {
    let idle = matches!(
        client.agent_get(relay),
        Ok(Some(ref i)) if matches!(i.agent_status, hd_herdr::AgentStatus::Idle | hd_herdr::AgentStatus::Done)
    );
    if idle {
        let pri = if n.priority == "high" { " (high)" } else { "" };
        let _ = client.agent_prompt(relay, &format!("[queue] new {id}{pri} from {}: {}", n.agent, n.title));
    }
}

pub fn run(sub: Option<QueueCmd>, popup: bool, seed: bool) -> ExitCode {
    let q = store();
    match sub {
        Some(QueueCmd::Push { kind, agent, title, body, options, priority }) => {
            let n = NewItem { kind, title, body: body.unwrap_or_default(), options, priority, ..Default::default() };
            match push(n, agent.as_deref()) {
                Ok(id) => {
                    println!("{id}");
                    ExitCode::SUCCESS
                }
                Err(e) => fail(e),
            }
        }
        Some(QueueCmd::List { json, all }) => {
            let es: Vec<Entry> = q.entries().into_iter().filter(|e| all || e.answer.is_none()).collect();
            if json {
                println!("{}", Value::Array(es.iter().map(entry_json).collect()));
            } else {
                println!("{} item(s) ({})", es.len(), q.path().display());
                for e in &es {
                    let i = &e.item;
                    let hi = if i.is_high() { "!" } else { " " };
                    println!("{:<5}{hi} {:<9} {:<8} {}: {}", i.id, i.kind, e.status(), i.agent, i.title);
                }
            }
            ExitCode::SUCCESS
        }
        Some(QueueCmd::Answer { id, action }) => match q.answer(&id, &action) {
            Ok(()) => {
                println!("{id}: {action}");
                for l in hd_queue::relay_pending_via(&q, &Client::new(), Some(&crate::inbox_cmd::intercom())) {
                    println!("{l}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        },
        Some(QueueCmd::Status { id, json }) => match q.get(&id) {
            Some(e) if json => {
                println!("{}", entry_json(&e));
                ExitCode::SUCCESS
            }
            Some(e) => {
                println!("{} {} {}", e.item.id, e.status(), e.answer.as_ref().map_or("-", |a| a.0.as_str()));
                ExitCode::SUCCESS
            }
            None => fail(format!("no item {id}")),
        },
        Some(QueueCmd::Tui) => tui(&q),
        Some(QueueCmd::Relay) => {
            for l in crate::on_push::sweep(&q, &decl().on_push) {
                println!("{l}");
            }
            for l in hd_queue::relay_pending_via(&q, &Client::new(), Some(&crate::inbox_cmd::intercom())) {
                println!("{l}");
            }
            ExitCode::SUCCESS
        }
        None if seed => {
            for i in hd_queue::sample_items() {
                let mut i = i;
                i.agent = if i.agent.is_empty() { "sample".into() } else { i.agent };
                match q.push(&i) {
                    Ok(id) => println!("pushed {id}: {}", i.title),
                    Err(e) => return fail(e),
                }
            }
            ExitCode::SUCCESS
        }
        None if popup => match hd_queue::popup(&q) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(e),
        },
        None => run(Some(QueueCmd::List { json: false, all: false }), false, false),
    }
}

fn tui(q: &StubQueue) -> ExitCode {
    let client = Client::new();
    let d = decl();
    let ic = crate::inbox_cmd::intercom();
    let mut tick = || -> Option<String> {
        // the runner relays when it is up; the app does it itself otherwise
        if !d.enabled || matches!(hd_runner::status(None), Ok(Some(_))) {
            return None;
        }
        hd_queue::relay_pending_via(q, &client, Some(&ic)).into_iter().find(|l| l.contains("relayed to") || l.contains("failed"))
    };
    match hd_queue::tui(q, &mut tick) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(e),
    }
}
