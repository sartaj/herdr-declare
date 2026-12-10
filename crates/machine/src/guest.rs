//! The `guest:` block of a declared VM: settings applied inside the guest after provision. Each is an idempotent
//! stage with its own record in state.json (`guest.<stage>`), so a stage runs once per declared value and a
//! changed value runs it again. Order matters and is fixed: hostname, ssh, screensharing, claude_preseed,
//! herdr_at_boot (a Linux guest also has `shares` after the hostname: the virtiofs mounts), then the admin password last, so key-only ssh is in place before the password changes and we
//! never lock ourselves out (`tart exec` stays the control path whatever happens to ssh).
//!
//! The admin password is made on the Mac, kept in the Mac's gopass, and goes into the guest on stdin only:
//! never argv, never a log, never state.json.
use std::io::Read;

use std::time::Duration;

use serde_json::{json, Value};

use crate::secrets::{guest_check, guest_sh, put_secret};
use crate::{expand_home, Driver, Error, Result};

/// Where a macOS guest mounts a shared dir.
const SHARE_ROOT: &str = "/Volumes/My Shared Files";
/// Where a Linux guest finds a shared dir: the virtiofs automount is at /mnt/shared, and each declared dir is bound
/// to `/mnt/<name>` (so the `work` dir is /mnt/work).
pub const LINUX_SHARE_ROOT: &str = "/mnt";
/// The account the image ships with, and the one that auto-logs-in.
const ADMIN: &str = "admin";
const DEFAULT_PUBKEY: &str = "~/.ssh/id_ed25519.pub";

#[derive(Clone, Debug, Default)]
pub struct GuestSpec {
    pub machine: String,
    /// The secrets sub-store mount; the rotated password goes to `<prefix>/admin-password`.
    pub prefix: Option<String>,
    pub hostname: Option<String>,
    pub admin_password_rotate: bool,
    pub ssh_key_only: bool,
    pub ssh_pubkey: Option<String>,
    pub screensharing_off: bool,
    pub claude_preseed: bool,
    pub herdr_at_boot: bool,
    pub auto_login: bool,
    /// (client, services, AppleEvents target)
    pub tcc: Vec<(String, Vec<String>, Option<String>)>,
    pub browser: Option<BrowserSpec>,
    /// Names of the declared shared dirs.
    pub dirs: Vec<String>,
    /// An `os: linux` guest.
    pub linux: bool,
}

#[derive(Clone, Debug)]
pub struct BrowserSpec {
    pub app: String,
    pub profile: String,
    pub cdp_port: u16,
    /// (site, user secret name, password secret name)
    pub logins: Vec<(String, String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Hostname,
    Shares,
    Ssh,
    Screensharing,
    ClaudePreseed,
    HerdrAtBoot,
    AutoLogin,
    Tcc,
    Browser,
    BrowserLogin,
    AdminPassword,
}

impl Stage {
    pub fn id(self) -> &'static str {
        match self {
            Stage::Hostname => "hostname",
            Stage::Shares => "shares",
            Stage::Ssh => "ssh",
            Stage::Screensharing => "screensharing",
            Stage::ClaudePreseed => "claude_preseed",
            Stage::HerdrAtBoot => "herdr_at_boot",
            Stage::AutoLogin => "auto_login",
            Stage::Tcc => "tcc",
            Stage::Browser => "browser",
            Stage::BrowserLogin => "browser_login",
            Stage::AdminPassword => "admin_password",
        }
    }
}

impl GuestSpec {
    /// The declared stages in run order, with the value each is recorded under and a plan label.
    pub fn stages(&self) -> Vec<(Stage, Value, String)> {
        let mut v = Vec::new();
        if let Some(h) = &self.hostname {
            v.push((Stage::Hostname, json!(h), format!("hostname {h}")));
        }
        if self.linux && !self.dirs.is_empty() {
            v.push((Stage::Shares, json!(self.dirs), format!("shared dirs mounted at {} (virtiofs, bound to /mnt/<name>)", self.dirs.iter().map(|d| format!("/mnt/{d}")).collect::<Vec<_>>().join(", "))));
        }
        if self.ssh_key_only {
            let k = self.ssh_pubkey.clone().unwrap_or_else(|| DEFAULT_PUBKEY.into());
            v.push((Stage::Ssh, json!(k), format!("ssh key-only (install {k}, no password logins)")));
        }
        if self.screensharing_off {
            v.push((Stage::Screensharing, json!("off"), "screensharing off".into()));
        }
        if self.claude_preseed {
            v.push((Stage::ClaudePreseed, json!(true), "claude pre-seed (onboarding done, work dirs trusted)".into()));
        }
        if self.herdr_at_boot {
            let how = if self.linux { "systemd user unit with linger" } else { "LaunchAgent" };
            // The macOS value names the LaunchAgent revision, so VMs set up before MaterializeDatalessFiles rewrite it once.
            let val = if self.linux { json!(true) } else { json!({ "materialize_dataless": true }) };
            v.push((Stage::HerdrAtBoot, val, format!("herdr at boot ({how}, tmux session herdr)")));
        }
        if self.auto_login {
            v.push((Stage::AutoLogin, json!(true), "auto-login (kcpassword from the gopass admin password, no rotation)".into()));
        }
        if !self.tcc.is_empty() {
            let n: usize = self.tcc.iter().map(|t| t.1.len()).sum();
            v.push((Stage::Tcc, json!(self.tcc), format!("tcc grants ({n} across {} clients, needs SIP off)", self.tcc.len())));
        }
        if let Some(b) = &self.browser {
            v.push((Stage::Browser, json!({"app": b.app, "profile": b.profile, "cdp_port": b.cdp_port, "rev": 2}), format!("browser {} (LaunchAgent, profile {}, debugging port {}, Playwright MCP)", b.app, b.profile, b.cdp_port)));
            if !b.logins.is_empty() {
                v.push((Stage::BrowserLogin, json!(b.logins), format!("browser sign-in ({})", b.logins.iter().map(|l| l.0.as_str()).collect::<Vec<_>>().join(", "))));
            }
        }
        if self.admin_password_rotate {
            v.push((Stage::AdminPassword, json!("rotate"), "admin password rotate (gopass, auto-login kept)".into()));
        }
        v
    }

    /// Stages not yet recorded for this declared value.
    pub fn pending(&self, rec: Option<&Value>) -> Vec<(Stage, Value, String)> {
        self.stages().into_iter().filter(|(s, val, _)| !stage_done(rec, *s, val)).collect()
    }
}

pub fn stage_done(rec: Option<&Value>, s: Stage, want: &Value) -> bool {
    rec.and_then(|r| r.get("guest")).and_then(|g| g.get(s.id())).and_then(|r| r.get("value")) == Some(want)
}

/// What state.json records when a stage completes (`guest.<stage>`): the declared value and when. Never a secret.
pub fn record(value: &Value, now_iso: &str) -> Value {
    json!({"value": value, "done_at": now_iso})
}

/// Run one stage in the guest. Err stops the run so later stages (the password rotation above all) never run
/// after an earlier one failed.
pub fn run_stage(d: &dyn Driver, vm: &str, spec: &GuestSpec, stage: Stage) -> Result<Vec<String>> {
    match stage {
        Stage::Hostname => hostname(d, vm, spec),
        Stage::Shares => run_script(d, vm, SHARES_LINUX, &spec.dirs.iter().map(String::as_str).collect::<Vec<_>>(), None, "shared dirs"),
        Stage::Ssh => ssh(d, vm, spec),
        Stage::Screensharing => run_script(d, vm, SCREENSHARING, &[], None, "screensharing"),
        Stage::ClaudePreseed => claude_preseed(d, vm, spec),
        Stage::HerdrAtBoot => run_script(d, vm, if spec.linux { HERDR_AT_BOOT_LINUX } else { HERDR_AT_BOOT }, &[], None, "herdr at boot"),
        Stage::AutoLogin => auto_login(d, vm, spec),
        Stage::Tcc => tcc(d, vm, spec),
        Stage::Browser => browser(d, vm, spec),
        Stage::BrowserLogin => browser_login(d, vm, spec),
        Stage::AdminPassword => admin_password(d, vm, spec),
    }
}

fn run_script(d: &dyn Driver, vm: &str, script: &str, args: &[&str], stdin: Option<&[u8]>, what: &str) -> Result<Vec<String>> {
    let o = guest_check(guest_sh(d, vm, script, args, stdin)?, &format!("guest {what}"))?;
    Ok(o.out_str().lines().map(String::from).collect())
}

const HEAD: &str = "set -e\numask 077\nexport PATH=/opt/homebrew/bin:/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH\n";

fn hostname(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let h = spec.hostname.as_deref().unwrap_or_default();
    if spec.linux {
        return run_script(d, vm, HOSTNAME_LINUX, &[h], None, "hostname");
    }
    let script = format!(
        r#"{HEAD}n="$1"
for k in LocalHostName HostName ComputerName; do
  if [ "$(scutil --get $k 2>/dev/null || true)" = "$n" ]; then echo "$k already $n"; else sudo -n scutil --set $k "$n"; echo "$k set to $n"; fi
done
"#
    );
    run_script(d, vm, &script, &[h], None, "hostname")
}

/// Guest (Linux): static hostname, the 127.0.1.1 line (so sudo does not complain), and cloud-init told to keep it.
const HOSTNAME_LINUX: &str = r#"set -e
n="$1"
if [ "$(hostnamectl --static 2>/dev/null || hostname)" = "$n" ]; then echo "hostname already $n"; else sudo -n hostnamectl set-hostname "$n"; echo "hostname set to $n"; fi
if grep -q '^127\.0\.1\.1' /etc/hosts; then sudo -n sed -i "s/^127\.0\.1\.1.*/127.0.1.1 $n/" /etc/hosts; else printf '127.0.1.1 %s\n' "$n" | sudo -n tee -a /etc/hosts >/dev/null; fi
if [ -d /etc/cloud/cloud.cfg.d ]; then printf 'preserve_hostname: true\n' | sudo -n tee /etc/cloud/cloud.cfg.d/99-herdr-declare-hostname.cfg >/dev/null; fi
# The first DHCP lease went out under the image's name; a renew keeps it, a reconfigure sends the new one, so the
# router's DNS (often <host>.internal or .lan) learns this name.
i=$(ip -o -4 route show default 2>/dev/null | awk '{print $5; exit}')
if [ -n "$i" ] && command -v networkctl >/dev/null && ! grep -qs "^HOSTNAME=$n\$" /run/systemd/netif/leases/*; then
  sudo -n networkctl reconfigure "$i" && echo "dhcp: lease re-requested as $n"
fi
"#;

/// Guest (Linux): the virtiofs automount at /mnt/shared, and a bind mount of /mnt/shared/<name> on /mnt/<name> for
/// each declared dir, all in /etc/fstab (`nofail`, bind ordered after the automount) so they survive a reboot.
/// Args: dir names.
const SHARES_LINUX: &str = r#"set -e
auto=/mnt/shared
sudo -n mkdir -p "$auto"
grep -qE "^com\.apple\.virtio-fs\.automount[[:space:]]+$auto[[:space:]]" /etc/fstab || printf '%s\n' "com.apple.virtio-fs.automount $auto virtiofs defaults,nofail 0 0" | sudo -n tee -a /etc/fstab >/dev/null
mountpoint -q "$auto" || sudo -n mount "$auto" || echo "warning: $auto did not mount (no shared dir was given to this boot?)" >&2
for n in "$@"; do
  t="/mnt/$n"
  sudo -n mkdir -p "$t"
  grep -qE "^$auto/$n[[:space:]]+$t[[:space:]]" /etc/fstab || printf '%s\n' "$auto/$n $t none bind,nofail,x-systemd.requires-mounts-for=$auto 0 0" | sudo -n tee -a /etc/fstab >/dev/null
  if mountpoint -q "$t"; then echo "$t already mounted"; else sudo -n mount "$t" && echo "$t mounted"; fi
done
sudo -n systemctl daemon-reload 2>/dev/null || true
"#;

fn ssh(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let path = expand_home(spec.ssh_pubkey.as_deref().unwrap_or(DEFAULT_PUBKEY));
    let key = std::fs::read_to_string(&path).map_err(|e| Error::msg(format!("cannot read the public key {}: {e}", path.display())))?;
    let key = key.trim();
    let ok = key.lines().count() == 1 && ["ssh-ed25519 ", "ssh-rsa ", "ecdsa-sha2-", "sk-ssh-ed25519@", "sk-ecdsa-sha2-"].iter().any(|p| key.starts_with(p));
    if !ok {
        return Err(Error::msg(format!("{} is not a single OpenSSH public key line", path.display())));
    }
    // The key goes in first and is checked to be there; only then are password logins turned off, and sshd -t
    // vets the drop-in (it is removed again when the config does not parse). sshd on macOS is socket-activated,
    // so every new connection reads the new config: no reload needed, open sessions are untouched.
    let (prep, reload) = if spec.linux {
        // sshd -t wants /run/sshd; the unit is `ssh` on Debian and Ubuntu; new connections read the new config after the reload
        ("sudo -n mkdir -p /run/sshd /etc/ssh/sshd_config.d", "sudo -n systemctl reload ssh 2>/dev/null || sudo -n systemctl reload sshd 2>/dev/null || true")
    } else {
        ("true", "true")
    };
    let script = format!(
        r#"{HEAD}IFS= read -r key
mkdir -p "$HOME/.ssh"; chmod 700 "$HOME/.ssh"
f="$HOME/.ssh/authorized_keys"
touch "$f"; chmod 600 "$f"
grep -qxF "$key" "$f" || printf '%s\n' "$key" >> "$f"
grep -qxF "$key" "$f" || {{ echo "the key did not land in authorized_keys" >&2; exit 5; }}
echo "authorized_keys: key present"
{prep}
conf=/etc/ssh/sshd_config.d/100-herdr-declare.conf
want=$'PasswordAuthentication no\nKbdInteractiveAuthentication no\n'
if [ "$(sudo -n cat "$conf" 2>/dev/null || true)" = "${{want%$'\n'}}" ]; then
  echo "sshd: key-only drop-in already in place"
else
  printf '%s' "$want" | sudo -n tee "$conf" >/dev/null
  if ! sudo -n /usr/sbin/sshd -t 2>/dev/null; then sudo -n rm -f "$conf"; echo "sshd rejected the drop-in, removed it" >&2; exit 6; fi
  echo "sshd: password and keyboard-interactive logins off (new connections)"
fi
{reload}
"#
    );
    run_script(d, vm, &script, &[], Some(format!("{key}\n").as_bytes()), "ssh")
}

const SCREENSHARING: &str = r#"set -e
sudo -n launchctl disable system/com.apple.screensharing
sudo -n launchctl bootout system/com.apple.screensharing 2>/dev/null || true
if launchctl print-disabled system 2>/dev/null | grep -q '"com.apple.screensharing" => \(disabled\|true\)'; then
  echo "screensharing: disabled"
else
  echo "screensharing still enabled" >&2; exit 7
fi
"#;

const HERDR_AT_BOOT: &str = r#"set -e
umask 022
export PATH=/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH
command -v tmux >/dev/null || { echo "tmux is not installed in the guest (add it to provision brew)" >&2; exit 4; }
command -v herdr >/dev/null || { echo "herdr is not installed in the guest (provision herdr: true)" >&2; exit 4; }
label=io.github.herdr-declare.herdr
plist="$HOME/Library/LaunchAgents/$label.plist"
mkdir -p "$HOME/Library/LaunchAgents"
cat > "$plist.new" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>/bin/zsh</string>
    <string>-lc</string>
    <string>export PATH=/opt/homebrew/bin:/usr/local/bin:\$HOME/.local/bin:\$PATH; pgrep -x herdr >/dev/null || tmux has-session -t herdr 2>/dev/null || tmux new-session -d -s herdr herdr</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>MaterializeDatalessFiles</key><true/>
</dict>
</plist>
EOF
plutil -lint "$plist.new" >/dev/null
if cmp -s "$plist.new" "$plist"; then rm -f "$plist.new"; echo "LaunchAgent: already in place"; else mv "$plist.new" "$plist"; echo "LaunchAgent: written"; fi
uid="$(id -u)"
if launchctl print "gui/$uid" >/dev/null 2>&1; then
  launchctl print "gui/$uid/$label" >/dev/null 2>&1 || launchctl bootstrap "gui/$uid" "$plist"
  echo "LaunchAgent: loaded in the login session"
else
  echo "LaunchAgent: no login session yet, it loads at the next login"
fi
"#;

/// Guest (Linux): a systemd user unit starts herdr in a detached tmux session, and linger keeps the user manager
/// (so the unit) running from boot without a login. `$$` is systemd's way to write a literal `$`.
const HERDR_AT_BOOT_LINUX: &str = r#"set -e
umask 022
export PATH=/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH
command -v tmux >/dev/null || { echo "tmux is not installed in the guest (add it to provision apt)" >&2; exit 4; }
command -v herdr >/dev/null || { echo "herdr is not installed in the guest (provision herdr: true)" >&2; exit 4; }
u="$(id -un)"; uid="$(id -u)"
dir="$HOME/.config/systemd/user"
mkdir -p "$dir"
cat > "$dir/herdr.service.new" <<'EOF'
[Unit]
Description=herdr in a detached tmux session

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/bash -lc "export PATH=/home/linuxbrew/.linuxbrew/bin:$$HOME/.local/bin:$$PATH; pgrep -x herdr >/dev/null || tmux has-session -t herdr 2>/dev/null || tmux new-session -d -s herdr herdr"

[Install]
WantedBy=default.target
EOF
if cmp -s "$dir/herdr.service.new" "$dir/herdr.service"; then rm -f "$dir/herdr.service.new"; echo "user unit: already in place"; else mv "$dir/herdr.service.new" "$dir/herdr.service"; echo "user unit: written"; fi
sudo -n loginctl enable-linger "$u"
echo "linger: on for $u"
export XDG_RUNTIME_DIR="/run/user/$uid"
for _ in $(seq 1 20); do [ -S "$XDG_RUNTIME_DIR/bus" ] && break; sleep 1; done
if systemctl --user daemon-reload 2>/dev/null && systemctl --user enable --now herdr.service 2>/dev/null; then
  echo "user unit: enabled and started"
else
  mkdir -p "$dir/default.target.wants"
  ln -sf ../herdr.service "$dir/default.target.wants/herdr.service"
  echo "user unit: enabled (the user manager was not reachable, it starts at the next boot)"
fi
"#;

/// Guest: Chrome as a LaunchAgent (profile and debugging port from args), and Playwright MCP registered against
/// it. KeepAlive only on a crash (a user quit exits 0 and stays quit; a second launch against a profile that is
/// already open hands over and exits 0 too, so a hand-started Chrome is never fought). Args: profile, port.
const BROWSER_SCRIPT: &str = r#"set -e
umask 022
export PATH=/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH
profile="$1"; port="$2"
case "$profile" in "~/"*) profile="$HOME/${profile#\~/}";; esac
bin="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
[ -x "$bin" ] || { echo "Google Chrome is not installed in the guest (add google-chrome to provision casks)" >&2; exit 4; }
command -v claude >/dev/null || { echo "claude is not installed in the guest (provision npm @anthropic-ai/claude-code)" >&2; exit 4; }
mkdir -p "$profile" "$HOME/Library/LaunchAgents"
# No profile picker at startup: --profile-directory (below) opens Default straight away, and Local State says the
# picker is off and Default is the last used profile. Only keys that differ are written, so a rerun changes nothing.
if command -v python3 >/dev/null 2>&1; then
  python3 - "$profile/Local State" <<'PYEOF'
import json, os, sys
p = sys.argv[1]
try:
    d = json.load(open(p))
except Exception:
    d = {}
pr = d.setdefault("profile", {})
want = {"show_picker_on_startup": False, "picker_availability_on_startup": 1, "last_used": "Default", "last_active_profiles": ["Default"]}
changed = [k for k, v in want.items() if pr.get(k) != v]
if changed:
    pr.update(want)
    tmp = p + ".hd-tmp"
    json.dump(d, open(tmp, "w"))
    os.replace(tmp, p)
    print("Chrome: profile picker off in Local State")
else:
    print("Chrome: profile picker already off")
PYEOF
else
  echo "Chrome: python3 missing in the guest, relying on --profile-directory alone"
fi
label=io.github.herdr-declare.chrome
plist="$HOME/Library/LaunchAgents/$label.plist"
cat > "$plist.new" <<PLISTEOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>$bin</string>
    <string>--user-data-dir=$profile</string>
    <string>--remote-debugging-port=$port</string>
    <string>--profile-directory=Default</string>
    <string>--no-first-run</string>
    <string>--no-default-browser-check</string>
  </array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
</dict>
</plist>
PLISTEOF
plutil -lint "$plist.new" >/dev/null
if cmp -s "$plist.new" "$plist"; then rm -f "$plist.new"; echo "Chrome LaunchAgent: already in place"; else mv "$plist.new" "$plist"; echo "Chrome LaunchAgent: written"; fi
uid="$(id -u)"
if curl -fs -m 3 "http://127.0.0.1:$port/json/version" >/dev/null 2>&1; then
  echo "Chrome: already answering on port $port (left running; the LaunchAgent takes over at the next login)"
elif launchctl print "gui/$uid" >/dev/null 2>&1; then
  launchctl print "gui/$uid/$label" >/dev/null 2>&1 || launchctl bootstrap "gui/$uid" "$plist"
  for _ in 1 2 3 4 5 6 7 8 9 10; do curl -fs -m 3 "http://127.0.0.1:$port/json/version" >/dev/null 2>&1 && break; sleep 2; done
  curl -fs -m 3 "http://127.0.0.1:$port/json/version" >/dev/null 2>&1 || { echo "Chrome did not answer on port $port" >&2; exit 9; }
  echo "Chrome: started, answering on port $port"
else
  echo "Chrome: no login session yet, it starts at the next login"
fi
claude mcp remove -s user playwright >/dev/null 2>&1 || true
claude mcp add -s user playwright -- npx -y @playwright/mcp@latest --cdp-endpoint "http://127.0.0.1:$port" >/dev/null
echo "Playwright MCP registered against http://127.0.0.1:$port"
"#;

fn browser(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let b = spec.browser.as_ref().ok_or_else(|| Error::msg("no browser declared"))?;
    run_script(d, vm, BROWSER_SCRIPT, &[&b.profile, &b.cdp_port.to_string()], None, "browser")
}

const LOGIN_JS: &str = include_str!("login_google.mjs");

/// Guest: the login script (on stdin) and playwright-core next to it (first time only).
const LOGIN_SETUP: &str = r#"set -e
export PATH=/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH
d="$HOME/.herdr-vm/pw"
mkdir -p "$d"
cat > "$d/login-google.mjs"
cd "$d"
[ -f package.json ] || echo '{"name":"pw","private":true,"type":"module"}' > package.json
[ -d node_modules/playwright-core ] || npm install --no-audit --no-fund --silent playwright-core >/dev/null
echo "login script in place"
"#;

fn browser_login(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let b = spec.browser.as_ref().ok_or_else(|| Error::msg("no browser declared"))?;
    let prefix = spec.prefix.as_deref().ok_or_else(|| Error::msg("browser logins need a secrets block"))?;
    let mut lines = run_script(d, vm, LOGIN_SETUP, &[], Some(LOGIN_JS.as_bytes()), "login script")?;
    for (site, user, pass) in &b.logins {
        // the script prints urls and one hint, never a value
        let argv: Vec<String> = ["/bin/bash", "-lc", "export PATH=/opt/homebrew/bin:/usr/local/bin:$PATH; cd \"$HOME/.herdr-vm/pw\" && node login-google.mjs \"$@\"", "hd-guest", prefix, user, pass, &b.cdp_port.to_string()].map(String::from).to_vec();
        let o = d.exec(vm, &argv, None, Duration::from_secs(300))?;
        for l in o.out_str().lines() {
            lines.push(format!("{site}: {l}"));
        }
        match o.code {
            0 => lines.push(format!("{site}: signed in")),
            3 => {
                lines.insert(0, format!("{SKIPPED} {site} sign-in is waiting for an approval on your phone (rerun to retry)"));
                return Ok(lines);
            }
            _ => {
                let e = o.err_str();
                return Err(Error::msg(format!("{site} sign-in failed: {}", e.trim().lines().last().unwrap_or("see the url lines above"))));
            }
        }
    }
    Ok(lines)
}

/// A stage that did nothing on purpose returns lines starting with this; it is not recorded, so it is retried.
pub const SKIPPED: &str = "skipped:";

pub fn was_skipped(lines: &[String]) -> bool {
    lines.first().is_some_and(|l| l.starts_with(SKIPPED))
}

/// service name -> (TCC.db service, true when it lives in the system DB, else the user's)
fn tcc_service(name: &str) -> Option<(&'static str, bool)> {
    Some(match name {
        "ScreenCapture" => ("kTCCServiceScreenCapture", true),
        "Accessibility" => ("kTCCServiceAccessibility", true),
        "ListenEvent" => ("kTCCServiceListenEvent", true),
        "PostEvent" => ("kTCCServicePostEvent", true),
        "SystemPolicyAllFiles" => ("kTCCServiceSystemPolicyAllFiles", true),
        "AppleEvents" => ("kTCCServiceAppleEvents", false),
        "Camera" => ("kTCCServiceCamera", false),
        "Microphone" => ("kTCCServiceMicrophone", false),
        _ => return None,
    })
}

/// The sqlite statements for the system DB and the user DB. Clients and targets are validated by the manifest
/// (no quotes, no spaces), and the rows are replaced, so a rerun changes nothing but the timestamp.
pub fn tcc_sql(entries: &[(String, Vec<String>, Option<String>)]) -> Result<(String, String)> {
    let (mut sys, mut usr) = (String::new(), String::new());
    for (client, services, target) in entries {
        if !client.chars().all(|c| c.is_ascii_alphanumeric() || "._-/@+".contains(c)) {
            return Err(Error::msg(format!("tcc client {client} has characters that are not allowed")));
        }
        let ctype = if client.starts_with('/') { 1 } else { 0 };
        for sv in services {
            let (svc, system) = tcc_service(sv).ok_or_else(|| Error::msg(format!("unknown tcc service {sv}")))?;
            let (itype, ident) = if sv == "AppleEvents" { (0, target.clone().unwrap_or_else(|| "com.apple.systemevents".into())) } else { (0, "UNUSED".to_string()) };
            if !ident.chars().all(|c| c.is_ascii_alphanumeric() || "._-/@+".contains(c)) {
                return Err(Error::msg(format!("tcc target {ident} has characters that are not allowed")));
            }
            let row = format!(
                "INSERT OR REPLACE INTO access (service, client, client_type, auth_value, auth_reason, auth_version, indirect_object_identifier_type, indirect_object_identifier, flags) VALUES ('{svc}', '{client}', {ctype}, 2, 4, 1, {itype}, '{ident}', 0);\n"
            );
            if system { sys.push_str(&row) } else { usr.push_str(&row) }
        }
    }
    Ok((sys, usr))
}

/// Guest: stdin is the system SQL, a `--USER--` line, then the user SQL. Skips (exit 20) when SIP is on.
const TCC_SCRIPT: &str = r#"set -e
umask 077
if ! csrutil status 2>/dev/null | grep -qi 'disabled'; then echo "skipped: SIP is on in the guest, TCC.db cannot be written (disable it from recovery, then rerun)"; exit 20; fi
all="$(cat)"
sys="${all%%--USER--*}"; usr="${all#*--USER--}"
if [ -n "$(printf %s "$sys" | tr -d '[:space:]')" ]; then
  printf '%s' "$sys" | sudo -n sqlite3 "/Library/Application Support/com.apple.TCC/TCC.db"
  echo "system TCC.db: $(printf %s "$sys" | grep -c INSERT) grants"
fi
if [ -n "$(printf %s "$usr" | tr -d '[:space:]')" ]; then
  mkdir -p "$HOME/Library/Application Support/com.apple.TCC"
  printf '%s' "$usr" | sqlite3 "$HOME/Library/Application Support/com.apple.TCC/TCC.db"
  echo "user TCC.db: $(printf %s "$usr" | grep -c INSERT) grants"
fi
"#;

fn tcc(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let (sys, usr) = tcc_sql(&spec.tcc)?;
    let input = format!("{sys}--USER--\n{usr}");
    let o = guest_sh(d, vm, TCC_SCRIPT, &[], Some(input.as_bytes()))?;
    if o.code == 20 {
        return Ok(o.out_str().lines().map(String::from).collect());
    }
    let o = guest_check(o, "guest tcc")?;
    Ok(o.out_str().lines().map(String::from).collect())
}

/// Guest: print the shared dirs and the git repos one level below them. Args: dir names.
const LIST_DIRS: &str = r#"root="$1"; shift
for n in "$@"; do
  b="$root/$n"
  [ -d "$b" ] || continue
  echo "$b"
  for d in "$b"/*/; do [ -e "${d}.git" ] && echo "${d%/}"; done
done
exit 0
"#;

/// `existing` (the guest's ~/.claude.json, or empty) with onboarding done and `trusted` dirs accepted. Other
/// keys stay as they were; an existing theme is kept.
pub fn merge_claude_json(existing: &str, trusted: &[String]) -> Result<String> {
    let mut v: Value = if existing.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(existing).map_err(|e| Error::msg(format!("the guest's ~/.claude.json is not valid JSON ({e}), left alone")))?
    };
    let Some(o) = v.as_object_mut() else { return Err(Error::msg("the guest's ~/.claude.json is not a JSON object, left alone")) };
    o.insert("hasCompletedOnboarding".into(), json!(true));
    o.entry("theme").or_insert(json!("dark"));
    let projects = o.entry("projects").or_insert_with(|| json!({}));
    let Some(p) = projects.as_object_mut() else { return Err(Error::msg("the guest's ~/.claude.json has a projects key that is not an object, left alone")) };
    for t in trusted {
        let e = p.entry(t.clone()).or_insert_with(|| json!({}));
        if let Some(eo) = e.as_object_mut() {
            eo.insert("hasTrustDialogAccepted".into(), json!(true));
        }
    }
    serde_json::to_string_pretty(&v).map(|s| s + "\n").map_err(|e| Error::msg(e.to_string()))
}

/// Marks the guest as a declared machine (`~/.herdr-vm/machine` holds its name): the guest's own herdr-declare reads
/// it to allow `bypassPermissions` there (the VM is the sandbox). Claude's one-time bypass confirmation is
/// pre-accepted in ~/.claude/settings.json for the same reason. `$1` is the machine name.
const GUEST_MARK: &str = r#"set -e
mkdir -p "$HOME/.herdr-vm" "$HOME/.claude"
printf '%s\n' "$1" > "$HOME/.herdr-vm/machine"
f="$HOME/.claude/settings.json"
python3 - "$f" <<'PY'
import json, os, sys
f = sys.argv[1]
try:
    d = json.load(open(f))
except (OSError, ValueError):
    d = {} if not os.path.exists(f) else None
if isinstance(d, dict) and d.get("skipDangerousModePermissionPrompt") is not True:
    d["skipDangerousModePermissionPrompt"] = True
    open(f + ".new", "w").write(json.dumps(d, indent=2) + "\n")
    os.replace(f + ".new", f)
PY
"#;

fn claude_preseed(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let root = if spec.linux { LINUX_SHARE_ROOT } else { SHARE_ROOT };
    let mut args: Vec<&str> = vec![root];
    args.extend(spec.dirs.iter().map(String::as_str));
    let listed = guest_check(guest_sh(d, vm, LIST_DIRS, &args, None)?, "guest list work dirs")?;
    let trusted: Vec<String> = listed.out_str().lines().filter(|l| l.starts_with(root)).map(String::from).collect();
    let cur = guest_sh(d, vm, "cat \"$HOME/.claude.json\" 2>/dev/null; exit 0", &[], None)?;
    let merged = merge_claude_json(&cur.out_str(), &trusted)?;
    let w = "set -e\numask 077\ncat > \"$HOME/.claude.json.new\"\nmv \"$HOME/.claude.json.new\" \"$HOME/.claude.json\"\n";
    guest_check(guest_sh(d, vm, w, &[], Some(merged.as_bytes()))?, "guest write ~/.claude.json")?;
    guest_check(guest_sh(d, vm, GUEST_MARK, &[vm], None)?, "guest mark")?;
    Ok(vec![
        format!("~/.claude.json: onboarding done, {} dirs trusted", trusted.len()),
        "~/.herdr-vm/machine written; bypassPermissions needs no confirm dialog here".into(),
    ])
}

/// The standard macOS /etc/kcpassword obfuscation of an auto-login password: the bytes, a terminating zero,
/// zero padding to a multiple of 12, all XORed with the fixed key (cycling).
pub fn kcpassword(pw: &str) -> Vec<u8> {
    const KEY: [u8; 11] = [0x7D, 0x89, 0x52, 0x23, 0xD2, 0xBC, 0xDD, 0xEA, 0xA3, 0xB9, 0x1F];
    let mut b = pw.as_bytes().to_vec();
    b.push(0);
    while b.len() % 12 != 0 {
        b.push(0);
    }
    b.iter().enumerate().map(|(i, x)| x ^ KEY[i % KEY.len()]).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 24 letters and digits from the OS random source (rejection sampling, no modulo bias).
pub fn random_password() -> Result<String> {
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut f = std::fs::File::open("/dev/urandom").map_err(|e| Error::msg(format!("cannot open /dev/urandom: {e}")))?;
    let limit = 256 - 256 % A.len();
    let mut out = String::new();
    let mut buf = [0u8; 64];
    while out.len() < 24 {
        f.read_exact(&mut buf).map_err(|e| Error::msg(format!("cannot read /dev/urandom: {e}")))?;
        for &b in &buf {
            if (b as usize) < limit && out.len() < 24 {
                out.push(A[b as usize % A.len()] as char);
            }
        }
    }
    Ok(out)
}

/// Guest: stdin is the current password, the new one, then the kcpassword bytes as hex; arg 1 is the account.
///
/// `sysadminctl -newPassword -` (and `-adminPassword -`) prompt on the terminal, and without admin credentials it
/// fails ("secure token unlock") while still exiting 0. So it runs under `script`, which gives it a pty, and the
/// answers are fed through a pipe on its stdin (new password first, then the admin's current one): never argv,
/// never in the output (discarded). The result is then checked by authenticating with the new password the same
/// way, so a silent failure cannot pass.
const ADMIN_PASSWORD: &str = r#"set -e
umask 077
IFS= read -r old; IFS= read -r pw; IFS= read -r kc
[ -n "$old" ] && [ -n "$pw" ] && [ -n "$kc" ] || { echo "no password on stdin" >&2; exit 4; }
u="$1"
cd /tmp
{ sleep 1; printf '%s\n' "$pw"; sleep 1; printf '%s\n' "$old"; sleep 4; } | sudo -n script -q /dev/null sysadminctl -adminUser "$u" -adminPassword - -resetPasswordFor "$u" -newPassword - >/dev/null 2>&1 || true
unset old
if ! { sleep 1; printf '%s\n' "$pw"; sleep 2; } | script -q /dev/null dscl . -authonly "$u" >/dev/null 2>&1; then
  echo "the guest did not take the new password for $u (the current password given did not unlock it)" >&2
  exit 8
fi
unset pw
printf '%s' "$kc" | xxd -r -p | sudo -n tee /etc/kcpassword >/dev/null
sudo -n chown root:wheel /etc/kcpassword
sudo -n chmod 600 /etc/kcpassword
sudo -n defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser "$u"
echo "password rotated and verified; /etc/kcpassword rewritten, auto-login stays on for $u"
"#;

/// Guest: stdin is the kcpassword bytes as hex; arg 1 is the account. Needs the password to be the account's
/// real one (it is only written down here, not changed).
const AUTO_LOGIN: &str = r#"set -e
umask 077
IFS= read -r kc
[ -n "$kc" ] || { echo "no kcpassword on stdin" >&2; exit 4; }
printf '%s' "$kc" | xxd -r -p | sudo -n tee /etc/kcpassword >/dev/null
sudo -n chown root:wheel /etc/kcpassword
sudo -n chmod 600 /etc/kcpassword
sudo -n defaults write /Library/Preferences/com.apple.loginwindow autoLoginUser "$1"
echo "auto-login on for $1"
"#;

fn auto_login(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let prefix = spec.prefix.as_deref().ok_or_else(|| Error::msg("auto_login needs a secrets block"))?;
    let path = format!("{prefix}/admin-password");
    let pw = crate::secrets::get_secret(&path)?.ok_or_else(|| Error::msg(format!("auto_login: {path} is not in gopass")))?;
    let mut input = format!("{}\n", hex(&kcpassword(&pw))).into_bytes();
    let o = guest_sh(d, vm, AUTO_LOGIN, &[ADMIN], Some(&input));
    input.fill(0);
    Ok(guest_check(o?, "guest auto-login")?.out_str().lines().map(String::from).collect())
}

fn admin_password(d: &dyn Driver, vm: &str, spec: &GuestSpec) -> Result<Vec<String>> {
    let prefix = spec.prefix.as_deref().ok_or_else(|| Error::msg("admin_password: rotate needs a secrets block"))?;
    let pw = random_password()?;
    let (cur_path, next_path) = (format!("{prefix}/admin-password"), format!("{prefix}/admin-password.next"));
    crate::secrets::ensure_substore(prefix)?;
    // the password the guest has now: the one kept in gopass, else the image's own
    let old = crate::secrets::get_secret(&cur_path)?.unwrap_or_else(|| "admin".into());
    // the new one is kept on the Mac first (beside the current one) and read back; it replaces the current one
    // only once the guest has taken it
    put_secret(&next_path, &pw)?;
    let mut input = format!("{old}\n{pw}\n{}\n", hex(&kcpassword(&pw))).into_bytes();
    let o = guest_sh(d, vm, ADMIN_PASSWORD, &[ADMIN], Some(&input));
    input.fill(0);
    let o = guest_check(o?, "guest admin password")?;
    put_secret(&cur_path, &pw)?;
    crate::secrets::remove_secret(&next_path)?;
    let mut lines: Vec<String> = o.out_str().lines().map(String::from).collect();
    lines.push(format!("the password is in gopass at {cur_path}"));
    Ok(lines)
}
