//! Subprocesses: argv only (never a shell), a process group each, a timeout that kills the group.
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::Error;

#[derive(Debug, Clone, Default)]
pub struct Out {
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Out {
    pub fn ok(&self) -> bool {
        self.code == 0
    }
    pub fn out_str(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    pub fn err_str(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }
}

pub struct Spec<'a> {
    pub argv: &'a [String],
    pub stdin: Option<&'a [u8]>,
    pub env: &'a [(String, String)],
    pub timeout: Duration,
}

/// Run to completion. `code` is -1 when the process died to a signal.
pub fn run(spec: &Spec) -> Result<Out, Error> {
    let Some((prog, args)) = spec.argv.split_first() else { return Err(Error::Msg("empty argv".into())) };
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(if spec.stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (k, v) in spec.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| Error::Spawn(prog.clone(), e.to_string()))?;
    let pgid = child.id() as i32;
    let writer = spec.stdin.map(|data| {
        let mut sin = child.stdin.take();
        let data = data.to_vec();
        std::thread::spawn(move || {
            if let Some(s) = sin.as_mut() {
                let _ = s.write_all(&data);
            }
            drop(sin);
        })
    });
    let reader = |mut s: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut b = Vec::new();
            let _ = s.read_to_end(&mut b);
            b
        })
    };
    let so = reader(Box::new(child.stdout.take().expect("piped")));
    let se = reader(Box::new(child.stderr.take().expect("piped")));
    let deadline = Instant::now() + spec.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() >= deadline => {
                // SAFETY: killpg on the group created by process_group(0) above.
                unsafe { libc::killpg(pgid, libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(Error::Msg(format!("wait failed: {e}"))),
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = so.join().unwrap_or_default();
    let stderr = se.join().unwrap_or_default();
    match status {
        Some(s) => Ok(Out { code: s.code().unwrap_or(-1), stdout, stderr }),
        None => Err(Error::Timeout(format!("{} (after {}s)", display_argv(spec.argv), spec.timeout.as_secs()))),
    }
}

/// Argv for messages: long args are cut, so a script or a payload never floods a log.
pub fn display_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|a| if a.len() > 80 { format!("{}...", a.chars().take(77).collect::<String>()) } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Start `argv` in its own session, detached from us, output appended to `log`. Returns the pid.
pub fn spawn_detached(argv: &[String], log: &Path) -> Result<u32, Error> {
    let Some((prog, args)) = argv.split_first() else { return Err(Error::Msg("empty argv".into())) };
    if let Some(d) = log.parent() {
        std::fs::create_dir_all(d).map_err(|e| Error::Msg(format!("cannot create {}: {e}", d.display())))?;
    }
    let f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(|e| Error::Msg(format!("cannot open {}: {e}", log.display())))?;
    let f2 = f.try_clone().map_err(|e| Error::Msg(e.to_string()))?;
    let mut cmd = Command::new(prog);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::from(f)).stderr(Stdio::from(f2));
    // SAFETY: setsid is async-signal-safe and runs in the forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| Error::Spawn(prog.clone(), e.to_string()))?;
    let pid = child.id();
    // not waited on: it must outlive us (it is reparented to launchd when we exit)
    std::mem::forget(child);
    Ok(pid)
}

/// Run with our own stdin/stdout/stderr (no capture), returning the exit code.
pub fn run_inherit(argv: &[String]) -> Result<i32, Error> {
    let Some((prog, args)) = argv.split_first() else { return Err(Error::Msg("empty argv".into())) };
    let st = Command::new(prog).args(args).status().map_err(|e| Error::Spawn(prog.clone(), e.to_string()))?;
    Ok(st.code().unwrap_or_else(|| {
        use std::os::unix::process::ExitStatusExt;
        128 + st.signal().unwrap_or(0)
    }))
}
