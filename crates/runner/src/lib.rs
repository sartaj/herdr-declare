//! hd-runner: the long-running `herdr-declare runner` (contract section 6): single instance, the herdr
//! event loop, per-agent dispatch, and the `runner: pane` jobs scheduler.
#![allow(clippy::collapsible_if)]
mod config;
mod dispatch;
mod events;
mod jobs;
mod lock;
mod queue;
mod rlog;

pub use config::RunnerConfig;
pub use hd_herdr::Client;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

#[derive(Default)]
pub struct RunnerOpts {
    /// Manifest path; default `ORCH_CONFIG`, else the repo's.
    pub config: Option<PathBuf>,
    /// Socket client; default `Client::new()` (`HERDR_SOCKET_PATH`, ...).
    pub client: Option<Client>,
    /// First reconnect delay; default 0.5 s (doubles to 30 s).
    pub backoff_min: Option<Duration>,
}

/// `runner --status`: `Some(pid)` while a live runner holds the lock.
pub fn status(config: Option<&std::path::Path>) -> Result<Option<u32>, String> {
    let (rc, _) = RunnerConfig::resolve(config)?;
    Ok(lock::status(&rc.lock_file))
}

/// Blocks until SIGTERM or SIGINT. A second instance prints `runner: already running (pid N)` and
/// returns Ok at once.
pub fn run(opts: RunnerOpts) -> anyhow::Result<()> {
    let (rc, _cfg) = RunnerConfig::resolve(opts.config.as_deref()).map_err(|e| anyhow::anyhow!("invalid config: {e}"))?;
    let _lock = match lock::acquire(&rc.lock_file)? {
        lock::Acquire::Got(f) => f,
        lock::Acquire::Held(pid) => {
            println!("runner: already running (pid {})", pid.map_or("?".to_string(), |p| p.to_string()));
            return Ok(());
        }
    };
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }
    let log = rlog::RunnerLog::new(rc.runner_log.clone());
    log.msg(&format!(
        "started pid={} approvals={} runner={}",
        std::process::id(),
        rc.engine("approvals"),
        rc.engine("runner")
    ));
    let client = opts.client.unwrap_or_default();
    let sh = dispatch::Shared::new(rc.clone(), client, log.clone());
    let jobs = {
        let (rc, log) = (rc.clone(), log.clone());
        std::thread::spawn(move || jobs::scheduler(rc, log, &STOP))
    };
    let relay = {
        let (rc, log, client) = (rc.clone(), log.clone(), sh.client.clone());
        std::thread::spawn(move || queue::relay_loop(rc, log, client, &STOP))
    };
    let mut ev = events::EventLoop::new(sh, &STOP, opts.backoff_min.unwrap_or(Duration::from_millis(500)));
    ev.run();
    log.msg("stopping");
    STOP.store(true, Ordering::Relaxed);
    let _ = jobs.join();
    let _ = relay.join();
    log.msg("stopped");
    Ok(())
}
