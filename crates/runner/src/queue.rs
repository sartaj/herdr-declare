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
    while !stop.load(Ordering::Relaxed) {
        // the manifest is re-read every 30 s; the log is checked every 3 s
        if n % 10 == 0 {
            decl = hm::read_manifest(&rc.config_path).ok().map(|m| m.queue());
        }
        n += 1;
        if let Some(d) = decl.as_ref().filter(|d| d.enabled && d.path.exists()) {
            let q = hd_queue::StubQueue::at(&d.path);
            if !q.unrelayed().is_empty() {
                for l in hd_queue::relay_pending(&q, &client) {
                    if l.contains("relayed to") || l.contains("failed") || l.contains("cannot record") {
                        log.msg(&format!("queue {l}"));
                    }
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
