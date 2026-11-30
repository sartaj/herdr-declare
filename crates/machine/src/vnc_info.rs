//! The hypervisor VNC address `tart run --vnc-experimental` prints (`vnc://:<password>@127.0.0.1:<port>`), kept in
//! a 0600 file. The password is never printed, logged or put in a Debug string.
use std::io::Write;
use std::os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde_json::json;

use crate::{Error, Result};

#[derive(Clone)]
pub struct VncInfo {
    pub host: String,
    pub port: u16,
    pub password: String,
}

impl std::fmt::Debug for VncInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VncInfo({}:{}, password hidden)", self.host, self.port)
    }
}

/// Find the URL in the run log: the info, and where its password sits (byte offset, length) in the log.
pub fn find_in_log(log: &[u8]) -> Option<(VncInfo, usize, usize)> {
    let pat = b"vnc://";
    // the last one: an earlier boot's line is already blanked
    let start = log.windows(pat.len()).rposition(|w| w == pat)? + pat.len();
    let end = start + log[start..].iter().position(|b| b.is_ascii_whitespace())?;
    let url = std::str::from_utf8(&log[start..end]).ok()?;
    let (auth, hostport) = url.rsplit_once('@')?;
    let password = auth.split_once(':').map_or(auth, |(_, p)| p);
    let (host, port) = hostport.rsplit_once(':')?;
    let at = start + auth.len() - password.len();
    Some((VncInfo { host: host.to_string(), port: port.parse().ok()?, password: password.to_string() }, at, password.len()))
}

/// Overwrite `len` bytes at `at` with `*`, in place (same length, so a process appending to the file is unharmed).
pub fn blank_in_file(path: &Path, at: usize, len: usize) {
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.write_all_at(&vec![b'*'; len], at as u64);
    }
}

/// `vnc://...@` with the credentials masked, for text that may quote the log.
pub fn redact(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("vnc://") {
        out.push_str(&rest[..i + 6]);
        rest = &rest[i + 6..];
        match (rest.find('@'), rest.find(char::is_whitespace)) {
            (Some(a), w) if w.is_none_or(|w| a < w) => {
                out.push_str("***");
                rest = &rest[a..];
            }
            _ => {}
        }
    }
    out.push_str(rest);
    out
}

pub fn save(path: &Path, i: &VncInfo) -> Result<()> {
    let dir = path.parent().ok_or_else(|| Error::msg("bad vnc file path"))?;
    std::fs::create_dir_all(dir).map_err(|e| Error::msg(format!("cannot create {}: {e}", dir.display())))?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let _ = std::fs::remove_file(path);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| Error::msg(format!("cannot write {}: {e}", path.display())))?;
    let body = json!({"host": i.host, "port": i.port, "password": i.password}).to_string();
    f.write_all(body.as_bytes()).map_err(|e| Error::msg(format!("cannot write {}: {e}", path.display())))
}

pub fn load(path: &Path) -> Option<VncInfo> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    Some(VncInfo { host: v["host"].as_str()?.to_string(), port: v["port"].as_u64()? as u16, password: v["password"].as_str()?.to_string() })
}
