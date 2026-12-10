//! Delivering answers to the asking agent, and working out who is asking.
use crate::{Intercom, StubQueue};
use hd_herdr::{AgentStatus, Client};

/// The agent name to file an item under: the explicit name, else `HERDR_AGENT`, else the name of the agent in the
/// pane herdr put this process in (`HERDR_PANE_ID`). Returns `(name, pane id)`.
pub fn resolve_agent(explicit: Option<&str>, client: &Client) -> Option<(String, Option<String>)> {
    let pane = std::env::var("HERDR_PANE_ID").ok().filter(|p| !p.is_empty());
    let name = explicit
        .map(str::to_string)
        .or_else(|| std::env::var("HERDR_AGENT").ok().filter(|v| !v.is_empty()))
        .or_else(|| {
            let p = pane.as_deref()?;
            let a = client.agent_get(p).ok().flatten()?;
            a.name.filter(|n| !n.is_empty())
        })?;
    Some((name, pane))
}

/// The one line sent to the agent.
pub fn relay_text(id: &str, action: &str) -> String {
    format!("[queue {id}] answer: {}", action.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Send every answered, not yet delivered item to its agent, only when that agent is idle (or done). A busy, blocked
/// or missing agent keeps the item pending for the next call. One process at a time (a file lock); returns log
/// lines. The relay event is appended right after the send.
pub fn relay_pending(q: &StubQueue, client: &Client) -> Vec<String> {
    relay_pending_via(q, client, None)
}

/// `relay_pending`, but with the intercom on (`ic` enabled) every answer goes to the asking agent as an inbox message from
/// `queue` at once: the agent's hooks hand it over without typing into its pane, so no idle wait is needed.
pub fn relay_pending_via(q: &StubQueue, client: &Client, ic: Option<&Intercom>) -> Vec<String> {
    let mut log = Vec::new();
    let Ok(Some(_guard)) = q.relay_lock() else { return log };
    for e in q.unrelayed() {
        let Some((action, _)) = &e.answer else { continue };
        let agent = &e.item.agent;
        if let Some(ic) = ic.filter(|i| i.enabled) {
            match ic.send(client, "queue", agent, None, &relay_text(&e.item.id, action)) {
                Ok((m, d)) => match q.mark_relayed(&e.item.id, agent) {
                    Ok(()) => log.push(format!("{}: relayed to {agent} as inbox message {} ({d})", e.item.id, m.id)),
                    Err(err) => log.push(format!("{}: sent to {agent} but cannot record it: {err}", e.item.id)),
                },
                Err(err) => log.push(format!("{}: inbox message to {agent} failed ({err}), kept pending", e.item.id)),
            }
            continue;
        }
        let info = match client.agent_get(agent) {
            Ok(Some(i)) => i,
            Ok(None) => {
                log.push(format!("{}: {agent} not running, kept pending", e.item.id));
                continue;
            }
            Err(err) => {
                log.push(format!("{}: herdr did not answer ({err}), kept pending", e.item.id));
                continue;
            }
        };
        if !matches!(info.agent_status, AgentStatus::Idle | AgentStatus::Done) {
            log.push(format!("{}: {agent} is {}, kept pending", e.item.id, info.agent_status));
            continue;
        }
        match client.agent_prompt(agent, &relay_text(&e.item.id, action)) {
            Ok(()) => match q.mark_relayed(&e.item.id, agent) {
                Ok(()) => log.push(format!("{}: relayed to {agent}", e.item.id)),
                Err(err) => log.push(format!("{}: sent to {agent} but cannot record it: {err}", e.item.id)),
            },
            Err(err) => log.push(format!("{}: send to {agent} failed ({err}), kept pending", e.item.id)),
        }
    }
    log
}
