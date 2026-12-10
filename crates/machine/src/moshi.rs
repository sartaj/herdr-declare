//! The `moshi:` stage of a declared VM: mosh and moshi-hook (Moshi's host daemon, getmoshi.app) set up in the
//! guest, paired to the phone with a token that comes from the guest's own gopass. Runs after the secrets sync.
//!
//! The token never leaves the guest: it is read from the guest's gopass inside the guest and handed to
//! `moshi-hook pair` in the environment (`MOSHI_PAIRING_TOKEN`), not argv, and anything the guest prints is
//! scrubbed of it before it comes back. The host's own moshi-hook pairing is never touched.
use std::time::Duration;

use serde_json::{json, Value};

use crate::secrets::{guest_check, guest_sh};
use crate::{Driver, Result};

/// The Homebrew formula (tap first).
pub const FORMULA: &str = "rjyo/moshi/moshi-hook";

#[derive(Clone, Debug)]
pub struct MoshiSpec {
    pub machine: String,
    /// The secrets sub-store mount, `herdr-vm/<machine>`.
    pub prefix: String,
    /// Secret name holding the pairing token.
    pub pair_token: String,
    pub hooks: Vec<String>,
    pub host_access: bool,
    pub name: String,
    /// Host command that gets the host link on stdin (never argv), run before the QR code.
    pub deliver: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not run, and why (the stage is retried on the next `up` or apply).
    Skipped(String),
    /// Ran; the lines say what was done.
    Done(Vec<String>),
    /// Ran, but one step is waiting on the phone (the host-access link was not claimed in time). Not recorded as
    /// done, so the next `up` or apply offers a fresh link; the `up` itself still succeeds.
    Pending(Vec<String>, String),
}

impl MoshiSpec {
    /// What state.json records on completion; compared on later runs so a changed block runs again.
    pub fn record(&self, now_iso: &str) -> Value {
        json!({"hooks": self.hooks, "host_access": self.host_access, "name": self.name, "done_at": now_iso})
    }

    pub fn is_done(&self, rec: Option<&Value>) -> bool {
        let Some(r) = rec.and_then(|r| r.get("moshi")) else { return false };
        r.get("hooks") == Some(&json!(self.hooks)) && r.get("host_access") == Some(&json!(self.host_access)) && r.get("name") == Some(&json!(self.name))
    }
}

/// Args: secret path, hooks (comma separated), host_access (1/0), display name, fallback host name.
/// Exit 10 prints why the stage was skipped on stdout.
const SCRIPT: &str = r#"set -e
umask 077
export PATH=/opt/homebrew/bin:/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH GOPASS_NO_REMINDERS=1 HOMEBREW_NO_AUTO_UPDATE=1
H="$HOME/.herdr-vm"
secret="$1"; hooks="$2"; hostaccess="$3"; name="$4"; fallback="$5"
command -v moshi-hook >/dev/null || { echo "moshi-hook is not installed in the guest" >&2; exit 4; }
command -v mosh-server >/dev/null || { echo "mosh-server is not installed in the guest" >&2; exit 4; }

# mosh starts `mosh-server` over a non-interactive ssh command: zsh reads ~/.zshenv for those, so brew's bin goes
# there. On Linux mosh comes from apt (/usr/bin), already on that PATH.
if [ "$(uname)" = Darwin ]; then
  bin="$(brew --prefix 2>/dev/null || echo /opt/homebrew)/bin"
  grep -qF "$bin" "$HOME/.zshenv" 2>/dev/null || printf '%s\n' "export PATH=\"$bin:\$PATH\"" >> "$HOME/.zshenv"
  echo "path: $bin on the PATH of non-interactive ssh (mosh-server)"
else
  # brew services drives systemd --user, which needs the user's runtime dir (linger keeps it up)
  export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
fi

fw=/usr/libexec/ApplicationFirewall/socketfilterfw
if "$fw" --getglobalstate 2>/dev/null | grep -qi 'enabled'; then
  ms="$(readlink -f "$(command -v mosh-server)")"
  { sudo -n "$fw" --add "$ms" && sudo -n "$fw" --unblockapp "$ms"; } >/dev/null || { echo "could not allow mosh-server through the guest firewall" >&2; exit 13; }
  echo "firewall: mosh-server allowed"
else
  echo "firewall: off, nothing to allow"
fi

if moshi-hook status --json </dev/null 2>/dev/null | grep -q '"paired":true'; then
  echo "pairing: already paired"
else
  export GOPASS_AGE_PASSWORD="$(cat "$H/age.pass")"
  tok="$(gopass -o show "$secret" </dev/null 2>/dev/null)" || tok=""
  tok="$(printf %s "$tok" | tr -d '[:space:]')"
  if [ -z "$tok" ]; then
    echo "the pairing token $secret is not in the guest gopass (get one in the Moshi app under Settings, Integrations, then gopass insert it on the Mac and rerun up)"
    exit 10
  fi
  rc=0
  out="$(MOSHI_PAIRING_TOKEN="$tok" moshi-hook pair --store file --name "$name" </dev/null 2>&1)" || rc=$?
  unset GOPASS_AGE_PASSWORD
  if [ "$rc" -ne 0 ]; then
    printf '%s\n' "${out//"$tok"/***}" | tail -n 4 >&2
    exit 11
  fi
  unset tok out
  echo "pairing: paired as $name"
fi

moshi-hook install --target "$hooks" </dev/null >/dev/null
echo "hooks: installed for $hooks"

# a brew-installed moshi-hook refuses `service install` and wants brew services; restart starts it when stopped
if brew list --formula moshi-hook >/dev/null 2>&1; then
  brew services restart moshi-hook </dev/null >/dev/null 2>&1 || { brew services restart moshi-hook </dev/null 2>&1 | tail -n 3 >&2; exit 14; }
  echo "service: brew service running"
elif moshi-hook service status </dev/null 2>&1 | grep -qi 'running'; then
  moshi-hook service restart </dev/null >/dev/null
  echo "service: restarted"
else
  moshi-hook service install </dev/null >/dev/null
  echo "service: installed"
fi

if [ "$hostaccess" = 1 ]; then
  if moshi-hook host list </dev/null 2>&1 | grep -qi 'no host pairings'; then
    # advertise the LAN address (reachable over a VPN too, where .local names usually are not)
    h="$(ipconfig getifaddr en0 2>/dev/null || hostname -I 2>/dev/null | awk '{print $1}' || true)"
    [ -n "$h" ] || { h="$(scutil --get LocalHostName 2>/dev/null || true)"; [ -n "$h" ] && h="$h.local"; }
    [ -n "$h" ] || h="$fallback"
    # `host setup` prints the pending link, then blocks until the phone claims it (or it expires). Run it
    # detached so the link reaches the Mac (and the phone) while it waits; the log is 0600 and removed later.
    log="$HOME/.herdr-vm/moshi-setup.log"
    mkdir -p "$HOME/.herdr-vm"; : > "$log"; chmod 600 "$log"
    nohup moshi-hook host setup --host "$h" --name "$name" --json </dev/null >"$log" 2>&1 &
    out=""
    for _ in $(seq 1 60); do
      out="$(grep -m1 -o '{.*"deepLink".*}' "$log" 2>/dev/null || true)"
      [ -n "$out" ] && break
      kill -0 $! 2>/dev/null || break
      sleep 1
    done
    if [ -z "$out" ]; then
      # never echo a link back: drop any line that carries one
      grep -v -i 'deeplink\|moshi://' "$log" | tail -n 6 >&2
      exit 12
    fi
    echo "host access: link ready for $h"
    # the Mac reads this line (it holds the one-time link) and drops it from what it prints
    printf 'HOSTSETUP:%s\n' "$out"
  else
    echo "host access: already claimed from the phone"
  fi
fi
"#;

/// Seconds from now until an ISO `expiresAt` (`2026-11-30T12:00:00Z`, fractions allowed); None if unparsable.
fn secs_until(iso: &str, now_unix: i64) -> Option<i64> {
    let b = iso.as_bytes();
    let n = |a: usize, z: usize| -> Option<i64> { iso.get(a..z)?.parse().ok() };
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let (y, m, d, hh, mm, ss) = (n(0, 4)?, n(5, 7)?, n(8, 10)?, n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let mut t = days * 86400 + hh * 3600 + mm * 60 + ss;
    // an explicit offset (+hh:mm / -hh:mm) after the seconds and optional fraction
    let rest = iso[19..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign @ ('+' | '-')) = rest.chars().next() {
        let off = rest.get(1..3)?.parse::<i64>().ok()? * 3600 + rest.get(4..6).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0) * 60;
        t -= if sign == '+' { off } else { -off };
    }
    Some(t - now_unix)
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Does the guest list a claimed host pairing? (`moshi-hook host list` says "No host pairings." until then.)
fn claimed(d: &dyn Driver, vm: &str) -> bool {
    let argv: Vec<String> = ["/bin/bash", "-c", "export PATH=/opt/homebrew/bin:/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$PATH; moshi-hook host list </dev/null 2>&1", "hd-guest"].map(String::from).to_vec();
    d.exec(vm, &argv, None, Duration::from_secs(60)).is_ok_and(|o| o.ok() && !o.out_str().to_lowercase().contains("no host pairings"))
}

/// Hand the one-time link to the phone two ways: a Moshi inbox notification from the guest (best effort), and a
/// QR code image opened on the Mac. Then wait for the claim until the link expires. The link is never printed.
fn deliver_and_wait(d: &dyn Driver, vm: &str, link: &str, expires_at: Option<&str>, deliver: &[String], lines: &mut Vec<String>) -> Result<bool> {
    let notify = ["/bin/bash", "-c", "export PATH=/opt/homebrew/bin:/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$PATH; moshi-hook notify --strict --source herdr-declare --title 'Pair this host' ", "hd-guest"].map(String::from).to_vec();
    match d.exec(vm, &notify, Some(link.as_bytes()), Duration::from_secs(90)) {
        Ok(o) if o.ok() => lines.push("host access: link sent to the Moshi inbox".into()),
        _ => lines.push("host access: Moshi inbox notification did not go through".into()),
    }
    if let Some((cmd, rest)) = deliver.split_first() {
        use std::io::Write;
        let sent = std::process::Command::new(cmd)
            .args(rest)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .and_then(|mut c| {
                if let Some(mut i) = c.stdin.take() {
                    i.write_all(link.as_bytes())?;
                }
                c.wait()
            })
            .is_ok_and(|s| s.success());
        lines.push(if sent { "host access: link handed to the deliver command".into() } else { "host access: the deliver command failed".into() });
    }
    let png = std::env::temp_dir().join(format!("herdr-declare-moshi-{vm}-{}.png", std::process::id()));
    match crate::qr::write_png(link, &png) {
        Ok(()) => {
            let opened = std::process::Command::new("open").arg(&png).status().is_ok_and(|s| s.success());
            lines.push(if opened { "host access: QR code opened on the Mac, scan it with the Moshi app".into() } else { format!("host access: QR code written to {}", png.display()) });
        }
        Err(e) => lines.push(format!("host access: no QR code ({e})")),
    }
    let wait = expires_at.and_then(|e| secs_until(e, now_unix())).unwrap_or(300).clamp(30, 900);
    let end = std::time::Instant::now() + Duration::from_secs(wait as u64);
    println!("moshi {vm}: waiting up to {wait}s for the phone to claim the host link");
    let mut ok = false;
    while std::time::Instant::now() < end {
        if claimed(d, vm) {
            ok = true;
            break;
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    let _ = std::fs::remove_file(&png);
    Ok(ok)
}

/// Run the stage in the guest. Idempotent: pairing is skipped when the guest is already paired, hooks and the
/// service are reapplied. A missing token skips the stage (Skipped), it is not an error.
pub fn stage(d: &dyn Driver, vm: &str, s: &MoshiSpec) -> Result<Outcome> {
    let secret = format!("{}/{}", s.prefix, s.pair_token);
    let hooks = s.hooks.join(",");
    let fallback = format!("{}.local", s.machine);
    let args = [secret.as_str(), hooks.as_str(), if s.host_access { "1" } else { "0" }, s.name.as_str(), fallback.as_str()];
    let o = guest_sh(d, vm, SCRIPT, &args, None)?;
    if o.code == 10 {
        return Ok(Outcome::Skipped(o.out_str().lines().last().unwrap_or("pairing token missing").to_string()));
    }
    let o = guest_check(o, "moshi stage")?;
    let mut lines: Vec<String> = Vec::new();
    let mut setup: Option<String> = None;
    for l in o.out_str().lines() {
        match l.strip_prefix("HOSTSETUP:") {
            Some(j) => setup = Some(j.to_string()),
            None => lines.push(l.to_string()),
        }
    }
    let Some(j) = setup else { return Ok(Outcome::Done(lines)) };
    let v: Value = serde_json::from_str(&j).unwrap_or(Value::Null);
    let pick = |ks: &[&str]| ks.iter().find_map(|k| v.get(*k).and_then(Value::as_str)).map(String::from);
    let Some(link) = pick(&["deepLink", "deeplink", "deep_link"]) else { return Ok(Outcome::Done(lines)) };
    let expires = pick(&["expiresAt", "expires_at"]);
    if deliver_and_wait(d, vm, &link, expires.as_deref(), &s.deliver, &mut lines)? {
        lines.push("host access: claimed from the phone".into());
        Ok(Outcome::Done(lines))
    } else {
        Ok(Outcome::Pending(lines, "the host link expired before the phone claimed it (rerun machine up for a fresh one)".into()))
    }
}
