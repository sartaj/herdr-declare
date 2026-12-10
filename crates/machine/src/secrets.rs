//! Secrets for a VM, from the Mac's gopass (age backend) into the guest's own gopass.
//!
//! Each machine has its own gopass sub-store, mounted at `herdr-vm/<machine>` (a separate folder, so its
//! recipients are its own). The guest makes its own age key at first sync; the host adds that public key as a
//! recipient of that sub-store only, and re-encrypts. The sub-store is then moved into the guest as one tar of
//! age-encrypted files: nothing secret is ever plaintext on the move, in argv, in a log, in state.json or in
//! the image. Inside the guest the env file and declared files are rendered from the guest's gopass.
//! The Mac's store is never mounted into the guest, and the guest can decrypt this sub-store only.
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::proc::{self, Out, Spec};
use crate::{Driver, Error, Result};

const SHORT: Duration = Duration::from_secs(120);
/// Where the guest keeps its own key material and rendered output.
pub const GUEST_DIR: &str = "~/.herdr-vm";

#[derive(Clone, Debug)]
pub struct SecretsSpec {
    pub machine: String,
    /// The sub-store mount, `herdr-vm/<machine>`.
    pub prefix: String,
    /// Every secret the machine may use.
    pub names: Vec<String>,
    /// (env var, secret name)
    pub env_vars: Vec<(String, String)>,
    /// (guest path, secret name)
    pub files: Vec<(String, String)>,
    /// Names in `names` that may be absent from the Mac's gopass for now (a secret still to come, like the
    /// Moshi pairing token): synced when present, skipped, not an error, when not.
    pub optional: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct SyncReport {
    /// The guest's age public key (public by design).
    pub recipient: String,
    pub names: Vec<String>,
    /// Optional names that were not in the Mac's gopass.
    pub absent: Vec<String>,
}

fn gopass_bin() -> String {
    if let Some(v) = std::env::var("HERDR_DECLARE_GOPASS").ok().filter(|v| !v.is_empty()) {
        return v;
    }
    if let Some(home) = std::env::var_os("HOME") {
        let p = std::path::Path::new(&home).join(".local/bin/gopass");
        if p.is_file() {
            return p.to_string_lossy().into_owned();
        }
    }
    "gopass".into()
}

/// Keychain service that holds the host's gopass age passphrase, so gopass can run with no tty.
/// Set once with: security add-generic-password -U -a "$USER" -s herdr-declare-gopass -w
const KEYCHAIN_SERVICE: &str = "herdr-declare-gopass";

fn host_age_password() -> Option<String> {
    if std::env::var_os("GOPASS_AGE_PASSWORD").is_some() {
        return None; // caller already provides it
    }
    let out = std::process::Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", KEYCHAIN_SERVICE, "-w"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v = String::from_utf8(out.stdout).ok()?.trim_end_matches('\n').to_string();
    (!v.is_empty()).then_some(v)
}

fn gopass(args: &[&str]) -> Result<Out> {
    gopass_in(args, None)
}

fn gopass_in(args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
    let argv: Vec<String> = std::iter::once(gopass_bin()).chain(args.iter().map(|s| s.to_string())).collect();
    let mut env = vec![("GOPASS_NO_REMINDERS".to_string(), "1".to_string())];
    if let Some(pw) = host_age_password() {
        env.push(("GOPASS_AGE_PASSWORD".to_string(), pw));
    }
    proc::run(&Spec { argv: &argv, stdin, env: &env, timeout: SHORT })
}

fn gopass_ok(args: &[&str]) -> Result<Out> {
    let o = gopass(args)?;
    if o.ok() {
        Ok(o)
    } else {
        // gopass never prints secret values on failure; the tail is enough to act on
        let e = o.err_str();
        let t: Vec<&str> = e.trim().lines().collect();
        Err(Error::Cmd { what: format!("gopass {}", args.first().unwrap_or(&"")), code: o.code, detail: t[t.len().saturating_sub(4)..].join(" | ") })
    }
}

/// Store `value` at `path` (inside a sub-store mount) in the Mac's gopass, replacing any old value. The value
/// goes in on stdin, never argv, and is read back to confirm it was stored.
pub fn put_secret(path: &str, value: &str) -> Result<()> {
    let o = gopass_in(&["insert", "--force", path], Some(value.as_bytes()))?;
    if !o.ok() {
        let e = o.err_str();
        let t: Vec<&str> = e.trim().lines().collect();
        return Err(Error::Cmd { what: "gopass insert".into(), code: o.code, detail: t[t.len().saturating_sub(4)..].join(" | ") });
    }
    let back = gopass_ok(&["show", "--password", path])?;
    if back.out_str().trim_end_matches('\n') != value {
        return Err(Error::msg(format!("gopass did not keep {path} (read back differs)")));
    }
    Ok(())
}

/// The value at `path`, or None when there is no such secret.
pub fn get_secret(path: &str) -> Result<Option<String>> {
    let o = gopass(&["show", "--password", path])?;
    if o.ok() {
        return Ok(Some(o.out_str().trim_end_matches('\n').to_string()));
    }
    if o.err_str().to_lowercase().contains("not found") || o.err_str().to_lowercase().contains("entry is not in the password store") {
        return Ok(None);
    }
    let e = o.err_str();
    let t: Vec<&str> = e.trim().lines().collect();
    Err(Error::Cmd { what: "gopass show".into(), code: o.code, detail: t[t.len().saturating_sub(3)..].join(" | ") })
}

/// Remove a secret (no error when it is already gone).
pub fn remove_secret(path: &str) -> Result<()> {
    let _ = gopass(&["rm", "--force", path])?;
    Ok(())
}

fn is_age_key(s: &str) -> bool {
    s.starts_with("age1") && s.len() > 20 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// The folder of the mounted sub-store, from `gopass config`.
pub fn store_dir(prefix: &str) -> Result<Option<PathBuf>> {
    let o = gopass_ok(&["config"])?;
    let want = format!("mounts.{prefix}.path");
    for l in o.out_str().lines() {
        if let Some((k, v)) = l.split_once(" = ")
            && k.trim() == want
        {
            return Ok(Some(expand_gopass_home(v.trim())));
        }
    }
    Ok(None)
}

/// `~` in gopass config paths means `GOPASS_HOMEDIR` when that is set (a scratch store), else `$HOME`.
fn expand_gopass_home(p: &str) -> PathBuf {
    match std::env::var("GOPASS_HOMEDIR").ok().filter(|h| !h.is_empty()) {
        Some(h) if p.starts_with("~/") => PathBuf::from(h).join(&p[2..]),
        _ => crate::expand_home(p),
    }
}

fn default_store_dir(prefix: &str) -> Result<PathBuf> {
    let o = gopass_ok(&["config"])?;
    let root = o
        .out_str()
        .lines()
        .find_map(|l| l.split_once(" = ").filter(|(k, _)| k.trim() == "mounts.path").map(|(_, v)| v.trim().to_string()))
        .ok_or_else(|| Error::msg("gopass has no root store: run `gopass setup --crypto age` first"))?;
    let root = expand_gopass_home(&root);
    let parent = root.parent().ok_or_else(|| Error::msg("gopass root store path has no parent"))?;
    Ok(parent.join(prefix.replace('/', "-")))
}

/// The sub-store, created and mounted when it is not there yet (the one thing this touches in the Mac's
/// gopass besides adding a recipient to it).
pub fn ensure_substore(prefix: &str) -> Result<PathBuf> {
    if let Some(p) = store_dir(prefix)? {
        return Ok(p);
    }
    let dir = default_store_dir(prefix)?;
    gopass_ok(&["init", "--store", prefix, "--path", &dir.to_string_lossy(), "--crypto", "age", "--storage", "fs"])?;
    store_dir(prefix)?.ok_or_else(|| Error::msg(format!("gopass did not mount {prefix}")))
}

fn recipients_of(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join(".age-recipients"))
        .map(|t| t.lines().map(|l| l.trim().to_string()).filter(|l| is_age_key(l)).collect())
        .unwrap_or_default()
}

/// Secret names in the sub-store dir (`<name>.age` files, nested folders allowed), without the suffix.
fn names_in(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            if p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')) {
                continue;
            }
            if p.is_dir() {
                walk(base, &p, out);
            } else if let Some(rel) = p.strip_prefix(base).ok().and_then(|r| r.to_str()).and_then(|r| r.strip_suffix(".age")) {
                out.push(rel.to_string());
            }
        }
    }
    let mut v = Vec::new();
    walk(dir, dir, &mut v);
    v.sort();
    v
}

/// The sub-store as one tar (every file in it is age-encrypted).
pub fn export(s: &SecretsSpec) -> Result<Vec<u8>> {
    export_with_absent(s).map(|(t, _)| t)
}

fn export_with_absent(s: &SecretsSpec) -> Result<(Vec<u8>, Vec<String>)> {
    // creates and mounts the sub-store when it is not there yet, so `gopass insert` has a place to write
    let dir = ensure_substore(&s.prefix)?;
    let have = names_in(&dir);
    let absent: Vec<String> = s.names.iter().filter(|n| !have.contains(n) && s.optional.contains(n)).cloned().collect();
    let missing: Vec<&String> = s.names.iter().filter(|n| !have.contains(n) && !s.optional.contains(n)).collect();
    if !missing.is_empty() {
        return Err(Error::msg(format!(
            "secrets missing from {}: {} (add each with `gopass insert {}/<name>`)",
            s.prefix,
            missing.iter().map(|m| m.as_str()).collect::<Vec<_>>().join(", "),
            s.prefix
        )));
    }
    let argv: Vec<String> =
        ["tar", "--no-xattrs", "--exclude=.git", "-C", &dir.to_string_lossy(), "-cf", "-", "."].map(String::from).to_vec();
    let o = proc::run(&Spec { argv: &argv, stdin: None, env: &[], timeout: SHORT })?;
    if !o.ok() {
        return Err(Error::Cmd { what: "tar".into(), code: o.code, detail: o.err_str() });
    }
    Ok((o.stdout, absent))
}

pub(crate) fn guest_sh(d: &dyn Driver, vm: &str, script: &str, args: &[&str], stdin: Option<&[u8]>) -> Result<Out> {
    let mut argv: Vec<String> = ["/bin/bash", "-c", script, "hd-guest"].map(String::from).to_vec();
    argv.extend(args.iter().map(|s| s.to_string()));
    d.exec(vm, &argv, stdin, Duration::from_secs(600))
}

pub(crate) fn guest_check(o: Out, what: &str) -> Result<Out> {
    if o.ok() {
        return Ok(o);
    }
    let e = o.err_str();
    let t: Vec<&str> = e.trim().lines().collect();
    Err(Error::Cmd { what: what.into(), code: o.code, detail: t[t.len().saturating_sub(4)..].join(" | ") })
}

const PRELUDE: &str = r#"set -e
umask 077
export PATH=/opt/homebrew/bin:/home/linuxbrew/.linuxbrew/bin:/usr/local/bin:$HOME/.local/bin:$PATH GOPASS_NO_REMINDERS=1
H="$HOME/.herdr-vm"
mkdir -p "$H"
"#;

/// Guest: its own age key (made once, passphrase kept beside it, 0600) in gopass; prints the public key.
fn script_key() -> String {
    format!(
        r#"{PRELUDE}
command -v gopass >/dev/null || {{ echo "gopass is not installed in the guest" >&2; exit 4; }}
[ -s "$H/age.pass" ] || LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 40 > "$H/age.pass"
export GOPASS_AGE_PASSWORD="$(cat "$H/age.pass")"
if ! gopass age identities 2>/dev/null | grep -q '^age1'; then
  gopass setup --crypto age --storage fs --name herdr-vm --email vm@localhost </dev/null >/dev/null
fi
gopass age identities </dev/null 2>/dev/null | grep '^age1' | head -1
"#
    )
}

/// Guest: unpack the sub-store tar (arg 2, on stdin when "-") into its folder, mount it, then render the
/// env file and the declared files from gopass. Args: prefix, then `ENV=name` words, `--`, then `path=name` words.
fn script_import() -> String {
    format!(
        r#"{PRELUDE}
export GOPASS_AGE_PASSWORD="$(cat "$H/age.pass")"
prefix="$1"; shift
dir="$H/store/$(printf %s "$prefix" | tr / _)"
mkdir -p "$dir"
find "$dir" -mindepth 1 -delete
tar -C "$dir" -xf -
gopass mounts </dev/null 2>/dev/null | grep -qF "$dir" || gopass mounts add "$prefix" "$dir" </dev/null >/dev/null
tmp="$H/env.tmp"; : > "$tmp"
while [ $# -gt 0 ] && [ "$1" != "--" ]; do
  var="${{1%%=*}}"; name="${{1#*=}}"
  val="$(gopass -o show "$prefix/$name" </dev/null)" || {{ echo "secret $name not readable in the guest" >&2; rm -f "$tmp"; exit 3; }}
  printf 'export %s=%q\n' "$var" "$val" >> "$tmp"
  shift
done
[ "$1" = "--" ] && shift
chmod 600 "$tmp"; mv "$tmp" "$H/env"
for w in "$@"; do
  path="${{w%%=*}}"; name="${{w#*=}}"
  case "$path" in "~/"*) path="$HOME/${{path#\~/}}";; esac
  mkdir -p "$(dirname "$path")"
  gopass cat "$prefix/$name" </dev/null > "$path.tmp" || {{ echo "secret $name not readable in the guest" >&2; rm -f "$path.tmp"; exit 3; }}
  chmod 600 "$path.tmp"; mv "$path.tmp" "$path"
done
# a Linux login bash reads ~/.profile only while there is no ~/.bash_profile, so none is made there
if [ "$(uname -s)" = Linux ]; then rcs="$HOME/.profile"; else rcs="$HOME/.zprofile $HOME/.bash_profile"; fi
for rc in $rcs; do
  grep -qF '.herdr-vm/env' "$rc" 2>/dev/null || printf '%s\n' '[ -f "$HOME/.herdr-vm/env" ] && . "$HOME/.herdr-vm/env"' >> "$rc"
done
"#
    )
}

/// The guest's age public key, creating the key on first call.
pub fn guest_key(d: &dyn Driver, vm: &str) -> Result<String> {
    let o = guest_check(guest_sh(d, vm, &script_key(), &[], None)?, "guest age key")?;
    let k = o.out_str().trim().to_string();
    if is_age_key(&k) {
        Ok(k)
    } else {
        Err(Error::msg("the guest did not report an age public key"))
    }
}

/// Push a sub-store tar into the guest and render env and files there.
pub fn import(d: &dyn Driver, vm: &str, s: &SecretsSpec, tar: &[u8]) -> Result<()> {
    let mut args: Vec<String> = vec![s.prefix.clone()];
    args.extend(s.env_vars.iter().map(|(v, n)| format!("{v}={n}")));
    args.push("--".into());
    args.extend(s.files.iter().map(|(p, n)| format!("{p}={n}")));
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    guest_check(guest_sh(d, vm, &script_import(), &refs, Some(tar))?, "guest secrets import").map(|_| ())
}

/// Boot-time sync: guest key, host recipient, export, import. Idempotent.
pub fn sync(d: &dyn Driver, vm: &str, s: &SecretsSpec) -> Result<SyncReport> {
    let key = guest_key(d, vm)?;
    let dir = ensure_substore(&s.prefix)?;
    if !recipients_of(&dir).contains(&key) {
        // re-encrypts the sub-store for the added key; needs the Mac's own age identity to be unlockable
        gopass_ok(&["recipients", "add", "--store", &s.prefix, "--force", &key])?;
    }
    let (tar, absent) = export_with_absent(s)?;
    // an absent optional secret is not rendered anywhere: only the env vars and files that use it are skipped
    let mut live = s.clone();
    live.env_vars.retain(|(_, n)| !absent.contains(n));
    live.files.retain(|(_, n)| !absent.contains(n));
    import(d, vm, &live, &tar)?;
    Ok(SyncReport { recipient: key, names: s.names.iter().filter(|n| !absent.contains(n)).cloned().collect(), absent })
}
