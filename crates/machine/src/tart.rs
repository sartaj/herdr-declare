//! The tart driver: argv only, a timeout on everything, `tart run` detached.
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::proc::{self, display_argv, Out, Spec};
use crate::{Driver, Error, Resources, Result, RunOpts, VmConfig, VmInfo};

const SHORT: Duration = Duration::from_secs(60);
/// Where the screenshot lands in the guest.
pub const GUEST_SHOT: &str = "/tmp/hd-shot.png";
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

pub struct Tart {
    bin: String,
    /// Run logs and pid files: `<state dir>/machines/<vm>/`.
    state_dir: PathBuf,
}

impl Tart {
    /// `state_dir` is the declared dir (`.herdr-declared`); `HERDR_DECLARE_TART` overrides the binary.
    pub fn new(state_dir: &Path) -> Self {
        let bin = std::env::var("HERDR_DECLARE_TART").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "tart".into());
        Tart { bin, state_dir: state_dir.to_path_buf() }
    }

    fn argv(&self, args: &[&str]) -> Vec<String> {
        std::iter::once(self.bin.clone()).chain(args.iter().map(|s| s.to_string())).collect()
    }

    fn tart(&self, args: &[&str], timeout: Duration) -> Result<Out> {
        proc::run(&Spec { argv: &self.argv(args), stdin: None, env: &[], timeout })
    }

    fn tart_ok(&self, args: &[&str], timeout: Duration) -> Result<Out> {
        let o = self.tart(args, timeout)?;
        if o.ok() {
            Ok(o)
        } else {
            Err(Error::Cmd { what: format!("tart {}", args.first().unwrap_or(&"")), code: o.code, detail: tail(&o.err_str()) })
        }
    }

    pub fn log_path(&self, vm: &str) -> PathBuf {
        self.state_dir.join("machines").join(vm).join("run.log")
    }

    fn exec_argv(&self, vm: &str, argv: &[String], stdin: bool) -> Vec<String> {
        let mut a = vec![self.bin.clone(), "exec".to_string()];
        if stdin {
            a.push("-i".into());
        }
        a.push(vm.to_string());
        // no `--`: tart (2.42) would take it as the command and exit 125
        a.extend(argv.iter().cloned());
        a
    }
}

fn tail(s: &str) -> String {
    let t = s.trim();
    let lines: Vec<&str> = t.lines().collect();
    lines[lines.len().saturating_sub(6)..].join(" | ")
}

fn jstr<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

impl Driver for Tart {
    fn name(&self) -> &'static str {
        "tart"
    }

    fn list(&self) -> Result<Vec<VmInfo>> {
        let o = self.tart_ok(&["list", "--format", "json"], SHORT)?;
        let v: Value = serde_json::from_slice(&o.stdout).map_err(|e| Error::msg(format!("tart list: bad json: {e}")))?;
        Ok(v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| {
                Some(VmInfo {
                    name: jstr(x, "Name")?.to_string(),
                    running: x.get("Running").and_then(Value::as_bool).unwrap_or(false),
                    source: jstr(x, "Source").unwrap_or("local").to_string(),
                })
            })
            .collect())
    }

    fn config(&self, vm: &str) -> Result<VmConfig> {
        let o = self.tart_ok(&["get", vm, "--format", "json"], SHORT)?;
        let v: Value = serde_json::from_slice(&o.stdout).map_err(|e| Error::msg(format!("tart get: bad json: {e}")))?;
        Ok(VmConfig {
            cpu: v.get("CPU").and_then(Value::as_u64).map(|c| c as u32),
            memory_mb: v.get("Memory").and_then(Value::as_u64),
            disk_gb: v.get("Disk").and_then(Value::as_u64),
        })
    }

    fn clone_vm(&self, image: &str, vm: &str) -> Result<()> {
        // a pull of a big image is long: an hour
        self.tart_ok(&["clone", image, vm], Duration::from_secs(3600)).map(|_| ())
    }

    fn set(&self, vm: &str, r: &Resources) -> Result<()> {
        let mut args: Vec<String> = vec!["set".into(), vm.into()];
        if let Some(c) = r.cpu {
            args.extend(["--cpu".into(), c.to_string()]);
        }
        if let Some(m) = r.memory_mb {
            args.extend(["--memory".into(), m.to_string()]);
        }
        if let Some(d) = r.disk_gb {
            args.extend(["--disk-size".into(), d.to_string()]);
        }
        if args.len() == 2 {
            return Ok(());
        }
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        self.tart_ok(&refs, SHORT).map(|_| ())
    }

    fn run_detached(&self, vm: &str, o: &RunOpts) -> Result<()> {
        let mut args: Vec<String> = vec!["run".into(), "--no-graphics".into(), "--no-audio".into()];
        if o.vnc {
            args.push("--vnc".into());
        }
        if let Some(i) = o.network.strip_prefix("bridged:") {
            args.push(format!("--net-bridged={i}"));
        } else if o.network == "softnet" {
            args.push("--net-softnet".into());
        }
        for (name, path) in &o.dirs {
            args.push(format!("--dir={name}:{}", path.display()));
        }
        args.push(vm.to_string());
        let argv: Vec<String> = std::iter::once(self.bin.clone()).chain(args).collect();
        let log = self.log_path(vm);
        let pid = proc::spawn_detached(&argv, &log)?;
        let _ = std::fs::write(log.with_file_name("run.pid"), format!("{pid}\n"));
        Ok(())
    }

    fn stop(&self, vm: &str) -> Result<()> {
        self.tart_ok(&["stop", vm, "--timeout", "30"], Duration::from_secs(90)).map(|_| ())
    }

    fn delete(&self, vm: &str) -> Result<()> {
        self.tart_ok(&["delete", vm], Duration::from_secs(300)).map(|_| ())
    }

    fn ip(&self, vm: &str) -> Result<String> {
        let o = self.tart_ok(&["ip", vm, "--wait", "60"], Duration::from_secs(90))?;
        Ok(o.out_str().trim().to_string())
    }

    fn exec(&self, vm: &str, argv: &[String], stdin: Option<&[u8]>, timeout: Duration) -> Result<Out> {
        let full = self.exec_argv(vm, argv, stdin.is_some());
        proc::run(&Spec { argv: &full, stdin, env: &[], timeout })
    }

    fn exec_inherit(&self, vm: &str, argv: &[String]) -> Result<i32> {
        use std::io::IsTerminal;
        let full = self.exec_argv(vm, argv, !std::io::stdin().is_terminal());
        proc::run_inherit(&full)
    }

    fn copy_in(&self, vm: &str, host: &Path, guest: &str) -> Result<()> {
        let data = std::fs::read(host).map_err(|e| Error::msg(format!("cannot read {}: {e}", host.display())))?;
        // the guest path is a positional parameter, never part of the script
        let argv: Vec<String> = ["/bin/sh", "-c", "mkdir -p \"$(dirname \"$1\")\" && cat > \"$1\"", "hd-copy", guest]
            .map(String::from)
            .to_vec();
        let o = self.exec(vm, &argv, Some(&data), Duration::from_secs(600))?;
        if o.ok() {
            Ok(())
        } else {
            Err(Error::Cmd { what: format!("copy_in {guest}"), code: o.code, detail: tail(&o.err_str()) })
        }
    }

    fn copy_out(&self, vm: &str, guest: &str, host: &Path) -> Result<()> {
        let argv: Vec<String> = ["/bin/cat", guest].map(String::from).to_vec();
        let o = self.exec(vm, &argv, None, Duration::from_secs(600))?;
        if !o.ok() {
            return Err(Error::Cmd { what: format!("copy_out {guest}"), code: o.code, detail: tail(&o.err_str()) });
        }
        if let Some(d) = host.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        std::fs::write(host, &o.stdout).map_err(|e| Error::msg(format!("cannot write {}: {e}", host.display())))
    }

    fn screenshot(&self, vm: &str) -> Result<Vec<u8>> {
        let shot: Vec<String> = ["screencapture", "-x", GUEST_SHOT].map(String::from).to_vec();
        let o = self.exec(vm, &shot, None, Duration::from_secs(60))?;
        if !o.ok() {
            return Err(Error::msg(format!(
                "screenshot failed in the guest (rc {}): {}. screencapture needs a logged-in desktop session in the VM; \
                 check the VM auto-logs in, or look at it over VNC (display: vnc)",
                o.code,
                tail(&o.err_str())
            )));
        }
        let cat: Vec<String> = ["/bin/cat", GUEST_SHOT].map(String::from).to_vec();
        let o = self.exec(vm, &cat, None, Duration::from_secs(60))?;
        if !o.ok() || !o.stdout.starts_with(&PNG_MAGIC) {
            return Err(Error::msg(format!(
                "screenshot: reading {GUEST_SHOT} gave no PNG (rc {}, {} bytes): {}",
                o.code,
                o.stdout.len(),
                tail(&o.err_str())
            )));
        }
        Ok(o.stdout)
    }

    fn wait_ready(&self, vm: &str, timeout: Duration) -> Result<()> {
        let t0 = Instant::now();
        let probe: Vec<String> = ["/usr/bin/true"].map(String::from).to_vec();
        loop {
            if let Ok(o) = self.exec(vm, &probe, None, Duration::from_secs(20))
                && o.ok()
            {
                return Ok(());
            }
            if t0.elapsed() > timeout {
                let log = std::fs::read_to_string(self.log_path(vm)).unwrap_or_default();
                return Err(Error::Timeout(format!(
                    "{vm} did not answer tart exec within {}s ({}); run log tail: {}",
                    timeout.as_secs(),
                    display_argv(&probe),
                    tail(&log)
                )));
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }
}

impl Tart {
    /// An interactive login shell in the guest, on our terminal. The guest shell's exit code.
    pub fn shell(&self, vm: &str) -> Result<i32> {
        let argv = vec![self.bin.clone(), "exec".into(), "-i".into(), "-t".into(), vm.into(), "/bin/zsh".into(), "-l".into()];
        proc::run_inherit(&argv)
    }
}
