//! Delivers answered owner-queue items to their agents (`queue:` block). The `queue tui` app does the same while no
//! runner is up; a file lock keeps the two from both sending.
use crate::config::RunnerConfig;
use crate::rlog::RunnerLog;
use hd_herdr::Client;
use hd_manifest as hm;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub fn relay_loop(rc: RunnerConfig, log: RunnerLog, client: Client, stop: &AtomicBool) {
    let mut n: u64 = 0;
    let mut decl: Option<hm::QueueDecl> = None;
    let mut ic: Option<hd_queue::Intercom> = None;
    while !stop.load(Ordering::Relaxed) {
        // the manifest is re-read every 30 s; the log is checked every 3 s
        if n % 10 == 0 {
            let m = hm::read_manifest(&rc.config_path).ok();
            decl = m.as_ref().map(|m| m.queue());
            ic = m.as_ref().map(|m| intercom(&m.intercom()));
        }
        n += 1;
        if let Some(d) = decl.as_ref().filter(|d| d.enabled && d.path.exists()) {
            let q = hd_queue::StubQueue::at(&d.path);
            if !q.unrelayed().is_empty() {
                for l in hd_queue::relay_pending_via(&q, &client, ic.as_ref()) {
                    if l.contains("relayed to") || l.contains("failed") || l.contains("cannot record") {
                        log.msg(&format!("queue {l}"));
                    }
                }
            }
        }
        // pending inbox messages for agents with no hook waiter: typed only into idle, unfocused, non-front panes (every 15 s)
        if n % 5 == 0
            && let Some(ic) = ic.as_ref().filter(|i| i.enabled && i.path.exists())
        {
            for l in ic.relay(&client) {
                if l.contains("typed to") {
                    log.msg(&format!("inbox {l}"));
                }
            }
        }
        for _ in 0..6 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

pub fn intercom(d: &hm::IntercomDecl) -> hd_queue::Intercom {
    hd_queue::Intercom {
        enabled: d.enabled,
        path: d.path.clone(),
        front: d.front.clone(),
        liaison: d.liaison.clone(),
        direct: d.direct.clone(),
        notify: d.notify,
    }
}
