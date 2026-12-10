//! A stable address for a VM's hypervisor VNC display. `tart run --vnc-experimental` listens on a random port with
//! a random password on every boot; `vnc_port` in the manifest pins one fixed port on the host, and this proxy
//! forwards each new connection to whatever the live port is (re-read from `vnc.json` per connection).
use std::io::Write;
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::proc::{self, Spec};
use crate::{Error, Result};

pub const LABEL_PREFIX: &str = "io.github.herdr-declare.vnc.";

pub fn label(vm: &str) -> String {
    format!("{LABEL_PREFIX}{vm}")
}

/// `<home>/Library/LaunchAgents`, or `HERDR_DECLARE_LAUNCHAGENTS`.
fn launch_agents_dir() -> PathBuf {
    if let Some(d) = std::env::var("HERDR_DECLARE_LAUNCHAGENTS").ok().filter(|v| !v.is_empty()) {
        return PathBuf::from(d);
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("Library/LaunchAgents")
}

/// This Mac's name on the LAN: `<LocalHostName>.local`, else the en0/en1 address.
pub fn lan_host() -> Option<String> {
    let run = |argv: &[&str]| -> Option<String> {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        let o = proc::run(&Spec { argv: &argv, stdin: None, env: &[], timeout: Duration::from_secs(5) }).ok()?;
        let s = o.out_str().trim().to_string();
        (o.ok() && !s.is_empty()).then_some(s)
    };
    if let Some(n) = run(&["scutil", "--get", "LocalHostName"]) {
        return Some(format!("{n}.local"));
    }
    ["en0", "en1"].iter().find_map(|i| run(&["ipconfig", "getifaddr", i]))
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The LaunchAgent that keeps `vnc-proxy` running: `argv` is the full command, `log` where its output goes.
pub fn render_plist(vm: &str, argv: &[String], env: &[(String, String)], log: &Path) -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n",
    );
    s += &format!("    <key>Label</key>\n    <string>{}</string>\n    <key>ProgramArguments</key>\n    <array>\n", xml(&label(vm)));
    for a in argv {
        s += &format!("        <string>{}</string>\n", xml(a));
    }
    s += "    </array>\n";
    if !env.is_empty() {
        s += "    <key>EnvironmentVariables</key>\n    <dict>\n";
        for (k, v) in env {
            s += &format!("        <key>{}</key>\n        <string>{}</string>\n", xml(k), xml(v));
        }
        s += "    </dict>\n";
    }
    s += "    <key>RunAtLoad</key>\n    <true/>\n    <key>KeepAlive</key>\n    <true/>\n";
    let l = xml(&log.to_string_lossy());
    s += &format!("    <key>StandardOutPath</key>\n    <string>{l}</string>\n    <key>StandardErrorPath</key>\n    <string>{l}</string>\n");
    s += "</dict>\n</plist>\n";
    s
}

fn launchctl(args: &[&str]) -> (bool, String) {
    let bin = std::env::var("HERDR_DECLARE_LAUNCHCTL").ok().filter(|v| !v.is_empty()).unwrap_or_else(|| "launchctl".into());
    let argv: Vec<String> = std::iter::once(bin).chain(args.iter().map(|s| s.to_string())).collect();
    match proc::run(&Spec { argv: &argv, stdin: None, env: &[], timeout: Duration::from_secs(30) }) {
        Ok(o) => (o.ok(), format!("{}{}", o.out_str(), o.err_str())),
        Err(e) => (false, e.to_string()),
    }
}

/// Write the agent's plist when it differs and (re)load it; load it when it is not loaded. Returns what was done.
pub fn install_agent(vm: &str, argv: &[String], env: &[(String, String)], log: &Path) -> Result<&'static str> {
    let dir = launch_agents_dir();
    std::fs::create_dir_all(&dir).map_err(|e| Error::msg(format!("cannot create {}: {e}", dir.display())))?;
    if let Some(p) = log.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let path = dir.join(format!("{}.plist", label(vm)));
    let text = render_plist(vm, argv, env, log);
    let domain = format!("gui/{}", unsafe { libc::getuid() });
    let target = format!("{domain}/{}", label(vm));
    let changed = std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str());
    if changed {
        std::fs::write(&path, &text).map_err(|e| Error::msg(format!("cannot write {}: {e}", path.display())))?;
        let _ = launchctl(&["bootout", &target]);
    } else if launchctl(&["print", &target]).0 {
        return Ok("already running");
    }
    let (ok, out) = launchctl(&["bootstrap", &domain, &path.to_string_lossy()]);
    if !ok {
        return Err(Error::msg(format!("launchctl bootstrap {}: {}", label(vm), out.trim())));
    }
    Ok(if changed { "installed" } else { "loaded" })
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    let _ = std::io::copy(&mut from, &mut to);
    let _ = to.flush();
    let _ = to.shutdown(Shutdown::Write);
    let _ = from.shutdown(Shutdown::Read);
}

fn serve(client: TcpStream, vnc_file: &Path) {
    let Some(info) = crate::vnc_info::load(vnc_file) else {
        return; // no live display: the client sees a closed connection
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let Ok(upstream) = TcpStream::connect_timeout(&addr, Duration::from_secs(3)) else {
        return;
    };
    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);
    let (Ok(c2), Ok(u2)) = (client.try_clone(), upstream.try_clone()) else {
        return;
    };
    let t = std::thread::spawn(move || pipe(c2, u2));
    pipe(upstream, client);
    let _ = t.join();
}

/// Listen on 0.0.0.0:`port` and forward every connection to the live VNC port in `vnc_file`. Does not return.
pub fn run_proxy(port: u16, vnc_file: PathBuf) -> Result<()> {
    let l = TcpListener::bind(("0.0.0.0", port)).map_err(|e| Error::msg(format!("cannot listen on 0.0.0.0:{port}: {e}")))?;
    eprintln!("vnc-proxy: listening on 0.0.0.0:{port}");
    for c in l.incoming() {
        match c {
            Ok(c) => {
                let f = vnc_file.clone();
                std::thread::spawn(move || serve(c, &f));
            }
            Err(e) => eprintln!("vnc-proxy: accept: {e}"),
        }
    }
    Ok(())
}
