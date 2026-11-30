//! 6.3 jobs scheduler: `runner: pane` jobs, one at a time, each with its own next-due time.
use crate::config::{parse_duration, RunnerConfig};
use crate::rlog::RunnerLog;
use hd_manifest as hm;
use serde_json::{json, Map, Value};
use std::fs::OpenOptions;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const ROTATE_BYTES: u64 = 5 * 1024 * 1024;
const DEFAULT_INTERVAL: Duration = Duration::from_secs(300);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);
const KILL_GRACE: Duration = Duration::from_secs(5);

fn epoch() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn load_state(rc: &RunnerConfig) -> Map<String, Value> {
    std::fs::read_to_string(&rc.jobs_state)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| if let Value::Object(m) = v { Some(m) } else { None })
        .unwrap_or_default()
}

fn save_state(rc: &RunnerConfig, st: &Map<String, Value>) {
    let _ = std::fs::create_dir_all(&rc.runner_dir);
    let tmp = rc.jobs_state.with_extension(format!("json.tmp{}", std::process::id()));
    let mut text = serde_json::to_string_pretty(&Value::Object(st.clone())).unwrap_or_default();
    text.push('\n');
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, &rc.jobs_state);
    }
}

/// Rotate `<id>.log` to `<id>.log.1` once it is at least 5 MB.
pub fn rotate(path: &std::path::Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= ROTATE_BYTES) {
        let mut to = path.as_os_str().to_os_string();
        to.push(".1");
        let _ = std::fs::rename(path, to);
    }
}

fn kill_group(pid: u32, sig: i32) {
    // SAFETY: killpg on the process group we created with process_group(0).
    unsafe {
        libc::killpg(pid as i32, sig);
    }
}

/// Spawn one job and wait for it. Returns `(rc, ms)`; rc 124 on timeout, 127 if it cannot spawn.
pub fn run_job(rc: &RunnerConfig, job: &hm::Job, stop: &AtomicBool) -> (i32, u128) {
    let started = Instant::now();
    let m = hm::machine();
    let ex = |s: &str| -> String {
        hm::expand_tokens(s, &m).replace("{python}", &m.python).replace("{herdr}", &m.herdr)
    };
    let argv: Vec<String> = job.command.iter().map(|s| ex(s)).collect();
    let Some(prog) = argv.first() else {
        return (127, 0);
    };
    let timeout = job.timeout.as_deref().and_then(parse_duration).unwrap_or(DEFAULT_TIMEOUT);
    let _ = std::fs::create_dir_all(&rc.jobs_dir);
    let log = rc.job_log(&job.id);
    rotate(&log);
    let Ok(out) = OpenOptions::new().create(true).append(true).open(&log) else {
        return (127, started.elapsed().as_millis());
    };
    let Ok(err) = out.try_clone() else {
        return (127, started.elapsed().as_millis());
    };
    let mut cmd = Command::new(prog);
    cmd.args(&argv[1..])
        .current_dir(&rc.root)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .process_group(0);
    for (k, v) in &job.env {
        cmd.env(k, ex(v));
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            use std::io::Write;
            if let Ok(mut f) = OpenOptions::new().append(true).open(&log) {
                let _ = writeln!(f, "runner: cannot spawn {prog}: {e}");
            }
            return (127, started.elapsed().as_millis());
        }
    };
    let pid = child.id();
    let code = |st: std::process::ExitStatus| st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0));
    let rc_val = loop {
        match child.try_wait() {
            Ok(Some(st)) => break code(st),
            Ok(None) => {}
            Err(_) => break -1,
        }
        let stopping = stop.load(Ordering::Relaxed);
        if started.elapsed() >= timeout || stopping {
            kill_group(pid, libc::SIGTERM);
            let t0 = Instant::now();
            while t0.elapsed() < KILL_GRACE {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            // the whole group goes, also when the leader already exited on TERM
            kill_group(pid, libc::SIGKILL);
            let _ = child.wait();
            break if stopping { 143 } else { 124 };
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    (rc_val, started.elapsed().as_millis())
}

fn nap(stop: &AtomicBool, d: Duration) {
    let t0 = Instant::now();
    while t0.elapsed() < d && !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The scheduler loop; returns when `stop` is set.
pub fn scheduler(rc: RunnerConfig, log: RunnerLog, stop: &AtomicBool) {
    let mut jobs: Vec<hm::Job> = Vec::new();
    let mut loaded = Instant::now() - Duration::from_secs(3600);
    let mut warned = String::new();
    while !stop.load(Ordering::Relaxed) {
        if loaded.elapsed() >= Duration::from_secs(30) {
            loaded = Instant::now();
            match hm::read_manifest(&rc.config_path) {
                Ok(m) => {
                    jobs = m.jobs().into_iter().filter(|j| j.runner == "pane").collect();
                    warned.clear();
                }
                Err(e) => {
                    let w = e.to_string();
                    if w != warned {
                        log.msg(&format!("jobs: manifest unreadable, keeping the previous job list: {}", w.lines().next().unwrap_or("")));
                        warned = w;
                    }
                }
            }
        }
        for job in &jobs {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let mut st = load_state(&rc);
            let interval = job.interval.as_deref().and_then(parse_duration).unwrap_or(DEFAULT_INTERVAL);
            let now = epoch();
            let due = match st.get(&job.id).and_then(|s| s.get("last_start")).and_then(Value::as_i64) {
                Some(last) => now >= last + interval.as_secs() as i64,
                None => true,
            };
            if !due {
                continue;
            }
            let start = epoch();
            let (code, ms) = run_job(&rc, job, stop);
            log.job(&job.id, code, ms);
            st.insert(job.id.clone(), json!({"last_start": start, "last_rc": code, "last_ms": ms as u64}));
            save_state(&rc, &st);
        }
        nap(stop, Duration::from_secs(1));
    }
}
