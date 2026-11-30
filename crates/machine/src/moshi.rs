//! The `moshi:` stage of a declared VM: mosh and moshi-hook (Moshi's host daemon, getmoshi.app) set up in the
//! guest, paired to the phone with a token that comes from the guest's own gopass. Runs after the secrets sync.
//!
//! The token never leaves the guest: it is read from the guest's gopass inside the guest and handed to
//! `moshi-hook pair` in the environment (`MOSHI_PAIRING_TOKEN`), not argv, and anything the guest prints is
//! scrubbed of it before it comes back. The host's own moshi-hook pairing is never touched.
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
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not run, and why (the stage is retried on the next `up` or apply).
    Skipped(String),
    /// Ran; the lines say what was done.
    Done(Vec<String>),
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
export PATH=/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH GOPASS_NO_REMINDERS=1 HOMEBREW_NO_AUTO_UPDATE=1
H="$HOME/.herdr-vm"
secret="$1"; hooks="$2"; hostaccess="$3"; name="$4"; fallback="$5"
command -v moshi-hook >/dev/null || { echo "moshi-hook is not installed in the guest" >&2; exit 4; }
command -v mosh-server >/dev/null || { echo "mosh-server is not installed in the guest" >&2; exit 4; }

# mosh starts `mosh-server` over a non-interactive ssh command: zsh reads ~/.zshenv for those, so brew's bin goes there
bin="$(brew --prefix 2>/dev/null || echo /opt/homebrew)/bin"
grep -qF "$bin" "$HOME/.zshenv" 2>/dev/null || printf '%s\n' "export PATH=\"$bin:\$PATH\"" >> "$HOME/.zshenv"
echo "path: $bin on the PATH of non-interactive ssh (mosh-server)"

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
  h="$(scutil --get LocalHostName 2>/dev/null || true)"
  if [ -n "$h" ]; then h="$h.local"; else h="$fallback"; fi
  rc=0
  out="$(moshi-hook host setup --host "$h" --name "$name" --json </dev/null 2>&1)" || rc=$?
  if [ "$rc" -ne 0 ]; then
    printf '%s\n' "$out" | tail -n 6 >&2
    exit 12
  fi
  echo "host access: set up for $h"
fi
"#;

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
    Ok(Outcome::Done(o.out_str().lines().map(String::from).collect()))
}
