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
    /// Account for the ssh fallback of `exec` (see `with_ssh_user`).
    ssh_user: Option<String>,
    /// The guests are Linux: bash for the interactive shell, and no screencapture.
    linux: bool,
    /// Per VM: does `tart exec` answer (the guest agent is installed)? Probed once per process.
    agent: std::sync::Mutex<std::collections::HashMap<String, bool>>,
}

impl Tart {
    /// `state_dir` is the declared dir (`.herdr-declared`); `HERDR_DECLARE_TART` overrides the binary.
    pub fn new(state_dir: &Path) -> Self {
        let bin = std::env::var("HERDR_DECLARE_TART").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "tart".into());
        Tart { bin, state_dir: state_dir.to_path_buf(), ssh_user: None, linux: false, agent: Default::default() }
    }

    /// While `tart exec` has no guest agent to talk to (a fresh install), run guest commands over ssh as `user`
    /// with the Mac's own key. Once the agent answers, `tart exec` is used as before.
    /// `user` or `user@host`: with a host (an mDNS name such as `admins-Virtual-Machine.local`) ssh goes there, for
    /// bridged guests whose address `tart ip` cannot find; without one, to the address `tart ip` gives.
    pub fn with_ssh_user(mut self, user: Option<String>) -> Self {
        self.ssh_user = user;
        self
    }

    /// The VM is an `os: linux` guest.
    pub fn with_linux(mut self, linux: bool) -> Self {
        self.linux = linux;
        self
    }

    fn agent_up(&self, vm: &str) -> bool {
        if let Some(b) = self.agent.lock().ok().and_then(|m| m.get(vm).copied()) {
            return b;
        }
        let full = self.exec_argv(vm, &["/usr/bin/true".to_string()], false);
        let up = proc::run(&Spec { argv: &full, stdin: None, env: &[], timeout: Duration::from_secs(20) }).is_ok_and(|o| o.ok());
        // only "up" is remembered: a VM without an agent is probed again, since the agent may be installed meanwhile
        if up && let Ok(mut m) = self.agent.lock() {
            m.insert(vm.to_string(), true);
        }
        up
    }

    fn ssh_argv(&self, vm: &str, user: &str, argv: &[String]) -> Result<Vec<String>> {
        let (user, ip) = match user.split_once('@') {
            Some((u, h)) => (u, h.to_string()),
            None => (user, self.ip(vm)?),
        };
        let quoted: Vec<String> = argv.iter().map(|a| format!("'{}'", a.replace('\'', "'\\''"))).collect();
        let mut a: Vec<String> = ["ssh", "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "LogLevel=ERROR", "-o", "ConnectTimeout=10"]
            .map(String::from)
            .to_vec();
        a.push(format!("{user}@{ip}"));
        a.push(quoted.join(" "));
        Ok(a)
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

/// The run flags a VM was started with, as read from its `tart run` process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFlags {
    /// `none`, `vnc` or `vnc-hypervisor`.
    pub display: String,
    /// `nat`, `softnet` or `bridged:<interface>`.
    pub network: String,
    /// The share names of the `--dir` flags.
    pub dirs: std::collections::BTreeSet<String>,
}

/// Parse one `ps` args line. None unless it is `tart run ... <vm>`.
pub fn parse_run_args(line: &str, vm: &str) -> Option<RunFlags> {
    let t: Vec<&str> = line.split_whitespace().collect();
    let at = t.windows(2).position(|w| w[0].rsplit('/').next() == Some("tart") && w[1] == "run")?;
    if *t.last()? != vm || t.len() < at + 3 {
        return None;
    }
    let flags = &t[at + 2..t.len() - 1];
    let mut f = RunFlags { display: "none".into(), network: "nat".into(), dirs: Default::default() };
    for a in flags {
        match *a {
            "--vnc" => f.display = "vnc".into(),
            "--vnc-experimental" => f.display = "vnc-hypervisor".into(),
            "--net-softnet" => f.network = "softnet".into(),
            _ => {
                if let Some(i) = a.strip_prefix("--net-bridged=") {
                    f.network = format!("bridged:{i}");
                } else if let Some(d) = a.strip_prefix("--dir=") {
                    f.dirs.insert(d.split(':').next().unwrap_or("").to_string());
                }
            }
        }
    }
    Some(f)
}

fn tail(s: &str) -> String {
    let red = crate::vnc_info::redact(s);
    let t = red.trim();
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
        if !o.vnc_hypervisor {
            // no hypervisor display any more: the saved address would point at nothing
            let _ = std::fs::remove_file(self.vnc_file(vm));
        }
        if o.vnc_hypervisor {
            args.push("--vnc-experimental".into());
            // a stale file from an earlier boot would point at a dead port
            let _ = std::fs::remove_file(self.vnc_file(vm));
            let _ = std::fs::remove_file(self.log_path(vm));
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
        if o.vnc_hypervisor {
            self.capture_vnc(vm, Duration::from_secs(60))?;
        }
        Ok(())
    }

    fn stop(&self, vm: &str) -> Result<()> {
        // Flush the guest's page cache first (best effort): `tart stop` force-kills after the timeout, and an Ubuntu
        // guest that ignores the ACPI request lost recently written files (zero-filled ~/.profile) without it.
        let _ = self.exec(vm, &["sync".to_string()], None, Duration::from_secs(30));
        self.tart_ok(&["stop", vm, "--timeout", "30"], Duration::from_secs(90)).map(|_| ())
    }

    fn delete(&self, vm: &str) -> Result<()> {
        self.tart_ok(&["delete", vm], Duration::from_secs(300)).map(|_| ())
    }

    fn ip(&self, vm: &str) -> Result<String> {
        // dhcp finds NAT guests; a bridged guest is only in the Mac's ARP table
        let o = self.tart(&["ip", vm, "--wait", "20"], Duration::from_secs(40))?;
        if o.ok() && !o.out_str().trim().is_empty() {
            return Ok(o.out_str().trim().to_string());
        }
        let o = self.tart_ok(&["ip", vm, "--wait", "40", "--resolver", "arp"], Duration::from_secs(70))?;
        Ok(o.out_str().trim().to_string())
    }

    fn exec(&self, vm: &str, argv: &[String], stdin: Option<&[u8]>, timeout: Duration) -> Result<Out> {
        if let Some(u) = &self.ssh_user
            && !self.agent_up(vm)
        {
            let full = self.ssh_argv(vm, u, argv)?;
            return proc::run(&Spec { argv: &full, stdin, env: &[], timeout });
        }
        let full = self.exec_argv(vm, argv, stdin.is_some());
        proc::run(&Spec { argv: &full, stdin, env: &[], timeout })
    }

    fn exec_inherit(&self, vm: &str, argv: &[String]) -> Result<i32> {
        use std::io::IsTerminal;
        if let Some(u) = &self.ssh_user
            && !self.agent_up(vm)
        {
            return proc::run_inherit(&self.ssh_argv(vm, u, argv)?);
        }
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
        // the hypervisor display, when the machine has one: works before login and needs no guest permission
        if self.vnc_file(vm).is_file()
            && let Ok(png) = self.vnc(vm).and_then(|mut v| v.screenshot_png())
        {
            return Ok(png);
        }
        if self.linux {
            return Err(Error::msg(format!(
                "{vm} is a Linux guest with no display to capture (display: none); a Linux guest has no hypervisor screenshot yet"
            )));
        }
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
    /// `<state dir>/machines/<vm>/`.
    pub fn vm_dir(&self, vm: &str) -> PathBuf {
        self.state_dir.join("machines").join(vm)
    }

    /// The flags the running VM was started with, or None when no `tart run` process for it can be found.
    pub fn running_flags(&self, vm: &str) -> Option<RunFlags> {
        let argv: Vec<String> = ["ps", "-axo", "args="].map(String::from).to_vec();
        let o = proc::run(&Spec { argv: &argv, stdin: None, env: &[], timeout: Duration::from_secs(10) }).ok()?;
        o.out_str().lines().find_map(|l| parse_run_args(l, vm))
    }

    /// Where the hypervisor VNC address and password are kept (0600).
    pub fn vnc_file(&self, vm: &str) -> PathBuf {
        self.vm_dir(vm).join("vnc.json")
    }

    /// The saved hypervisor VNC address, or why there is none.
    pub fn vnc_info(&self, vm: &str) -> Result<crate::vnc_info::VncInfo> {
        crate::vnc_info::load(&self.vnc_file(vm)).ok_or_else(|| {
            Error::msg(format!("{vm} has no hypervisor VNC display: declare display: vnc-hypervisor and restart the machine (down, then up)"))
        })
    }

    /// A connection to the hypervisor VNC display of `vm`.
    pub fn vnc(&self, vm: &str) -> Result<crate::vnc::Vnc> {
        let i = self.vnc_info(vm)?;
        crate::vnc::Vnc::connect(&i.host, i.port, &i.password)
    }

    /// After `tart run --vnc-experimental`: read the `vnc://:<password>@host:port` line from the run log, keep it in
    /// `vnc.json` (0600, dir 0700), and blank the password in the log so it is not left lying around.
    fn capture_vnc(&self, vm: &str, timeout: Duration) -> Result<()> {
        let log = self.log_path(vm);
        let t0 = Instant::now();
        loop {
            if let Some((info, at, len)) = std::fs::read(&log).ok().and_then(|b| crate::vnc_info::find_in_log(&b)) {
                crate::vnc_info::save(&self.vnc_file(vm), &info)?;
                crate::vnc_info::blank_in_file(&log, at, len);
                return Ok(());
            }
            if t0.elapsed() > timeout {
                let l = std::fs::read_to_string(&log).unwrap_or_default();
                return Err(Error::Timeout(format!("tart printed no VNC address within {}s; run log tail: {}", timeout.as_secs(), tail(&l))));
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }

    /// An interactive login shell in the guest, on our terminal. The guest shell's exit code.
    pub fn shell(&self, vm: &str) -> Result<i32> {
        let sh = if self.linux { "/bin/bash" } else { "/bin/zsh" };
        let argv = vec![self.bin.clone(), "exec".into(), "-i".into(), "-t".into(), vm.into(), sh.into(), "-l".into()];
        proc::run_inherit(&argv)
    }
}
