//! Read-only smoke test: agent list, snapshot summary, 10 s of agent_status_changed for one pane.
//! Calls only agent.list, agent.get, session.snapshot, pane.read and events.subscribe.
use hd_herdr::{Client, StreamItem, Subscription};
use std::time::{Duration, Instant};

fn main() {
    let c = Client::new();
    println!("socket: {}", c.socket_path().display());
    let agents = c.agent_list().expect("agent.list");
    println!("agents: {}", agents.len());
    for a in &agents {
        println!(
            "  {} name={:?} agent={:?} status={} seq={} rev={}",
            a.pane_id, a.name, a.agent, a.agent_status, a.state_change_seq, a.revision
        );
    }
    println!("agent.get(missing) = {:?}", c.agent_get("no-such-agent-zz").map(|o| o.map(|a| a.pane_id)));
    let snap = c.session_snapshot().expect("session.snapshot");
    println!(
        "snapshot: protocol={} version={} workspaces={} tabs={} panes={} agents={} layouts={}",
        snap.protocol, snap.version, snap.workspaces.len(), snap.tabs.len(), snap.panes.len(),
        snap.agents.len(), snap.layouts.len()
    );
    let Some(first) = agents.first() else { return };
    let read = c.agent_read(&first.pane_id, "recent", Some(3)).expect("agent.read");
    println!("agent.read {}: {} bytes", first.pane_id, read.len());
    let pr = c.pane_read(&first.pane_id, "visible", 3).expect("pane.read");
    println!("pane.read rev={} bytes={}", pr.revision, pr.text.len());

    match c.subscribe(&[Subscription::agent_status_changed("w9:p99")]) {
        Err(e) => println!("subscribe(missing pane) -> Err({e}) code={:?}", e.code()),
        Ok(_) => println!("subscribe(missing pane) unexpectedly ok"),
    }

    let pane = std::env::args().nth(1).unwrap_or_else(|| first.pane_id.clone());
    println!("subscribing agent_status_changed on {pane} for 10s");
    let mut s = c
        .subscribe(&[Subscription::agent_status_changed(&pane), Subscription::new("pane.created")])
        .expect("subscribe");
    let end = Instant::now() + Duration::from_secs(10);
    let mut n = 0;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match s.next_timeout(left) {
            None => break,
            Some(StreamItem::Event(e)) => {
                n += 1;
                println!("event {} pane={:?} status={:?}", e.kind, e.pane_id, e.agent_status);
            }
            Some(StreamItem::Lost) => { println!("LOST"); break }
            Some(StreamItem::Closed(r)) => { println!("CLOSED {r}"); break }
        }
    }
    println!("done, {n} events in 10s (idle panes emit none)");
}
