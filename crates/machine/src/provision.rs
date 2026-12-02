//! Once-per-new-VM setup: brew, casks, npm, herdr, run commands. Each step is one `tart exec`; the step ids are
//! recorded in state.json as they finish, so an interrupted provision resumes where it stopped.
use std::time::Duration;

use crate::{Driver, Error, Result};

pub const HERDR_DECLARE_REPO: &str = "https://github.com/sartaj/herdr-declare";
const STEP_TIMEOUT: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug, Default)]
pub struct ProvisionSpec {
    pub brew: Vec<String>,
    pub npm: Vec<String>,
    pub run: Vec<String>,
    pub herdr: bool,
    /// Homebrew casks, installed after the formulae.
    pub casks: Vec<String>,
    /// Install Homebrew first.
    pub homebrew: bool,
    /// The machine has secrets: gopass and age go in too.
    pub secrets: bool,
    /// The machine has a `moshi:` block: mosh and moshi-hook go in (tap first).
    pub moshi: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Recorded in state.json, e.g. `brew:gh`, `npm:@anthropic-ai/claude-code`, `herdr`, `run:0`.
    pub id: String,
    pub label: String,
}

/// Steps in order. brew first (also what herdr needs), then npm, herdr, then the manifest's commands.
pub fn steps(s: &ProvisionSpec) -> Vec<Step> {
    let mut v = Vec::new();
    if s.homebrew {
        v.push(Step { id: "homebrew".into(), label: "install Homebrew".into() });
    }
    let mut brew: Vec<String> = s.brew.clone();
    if s.secrets {
        for p in ["gopass", "age"] {
            if !brew.iter().any(|b| b == p) {
                brew.push(p.into());
            }
        }
    }
    if s.moshi {
        for p in ["mosh", crate::moshi::FORMULA] {
            if !brew.iter().any(|b| b == p) {
                brew.push(p.into());
            }
        }
    }
    if !s.npm.is_empty() && !brew.iter().any(|b| b == "node") {
        // npm needs node; the base image may not have it
        brew.insert(0, "node".into());
    }
    for p in brew {
        v.push(Step { id: format!("brew:{p}"), label: format!("brew install {p}") });
    }
    for p in &s.casks {
        v.push(Step { id: format!("cask:{p}"), label: format!("brew install --cask {p}") });
    }
    for p in &s.npm {
        v.push(Step { id: format!("npm:{p}"), label: format!("npm install -g {p}") });
    }
    if s.herdr {
        v.push(Step { id: "herdr".into(), label: "install herdr and build herdr-declare".into() });
    }
    for (i, c) in s.run.iter().enumerate() {
        let short: String = c.chars().take(60).collect();
        // keyed by content too: an edited or inserted command is a new step, not one already done
        v.push(Step { id: format!("run:{i}:{:016x}", run_hash(c)), label: format!("run {short}") });
    }
    v
}

/// FNV-1a of a run command, for its step id.
fn run_hash(c: &str) -> u64 {
    c.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

const ENV: &str = "export PATH=/opt/homebrew/bin:/usr/local/bin:$HOME/.local/bin:$HOME/.cargo/bin:$PATH HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ENV_HINTS=1 NONINTERACTIVE=1; ";

/// A login zsh, the script as one argv word, values as positional parameters (never spliced into the script).
fn zsh(script: &str, args: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = ["/bin/zsh", "-lc", &format!("{ENV}{script}"), "hd-provision"].map(String::from).to_vec();
    a.extend(args.iter().map(|s| s.to_string()));
    a
}

/// `$1` is a formula, or `user/tap/formula`: the tap goes in first, and when this brew refuses an untrusted tap
/// only that formula is trusted (the way the host did it) and the install is retried.
const HOMEBREW_SCRIPT: &str = r#"set -e
if [ ! -x /opt/homebrew/bin/brew ]; then
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
fi
grep -qF 'brew shellenv' "$HOME/.zprofile" 2>/dev/null || printf '%s\n' 'eval "$(/opt/homebrew/bin/brew shellenv)"' >> "$HOME/.zprofile"
/opt/homebrew/bin/brew --version
"#;

const BREW_SCRIPT: &str = r#"case "$1" in
  */*/*)
    brew list --formula "${1##*/}" >/dev/null 2>&1 && exit 0
    brew tap "${1%/*}"
    brew install "$1" || { brew trust --formula "$1" && brew install "$1"; }
    ;;
  *) brew list "$1" >/dev/null 2>&1 || brew install "$1" ;;
esac
"#;

/// Install the cask when missing, then clear the quarantine flag on its apps (always, so an already-installed
/// cask is fixed too): without that Gatekeeper's "downloaded from the Internet" dialog blocks the app headlessly.
const CASK_SCRIPT: &str = r#"brew list --cask "$1" >/dev/null 2>&1 || brew install --cask "$1"
brew list --cask "$1" 2>/dev/null | grep '\.app\(/\|$\)' | sed 's#\.app/.*#.app#' | sort -u | while IFS= read -r app; do
  for t in "$app" "/Applications/$(basename "$app")"; do
    [ -e "$t" ] && sudo -n xattr -dr com.apple.quarantine "$t" 2>/dev/null || true
  done
done
exit 0
"#;

const HERDR_SCRIPT: &str = r#"set -e
brew list herdr >/dev/null 2>&1 || brew install herdr
command -v cargo >/dev/null || brew install rust
d="$HOME/herdr-declare"
if [ -d "$d/.git" ]; then git -C "$d" pull --ff-only; else git clone "$1" "$d"; fi
(cd "$d" && cargo build --release)
mkdir -p "$HOME/.local/bin"
ln -sf "$d/target/release/herdr-declare" "$HOME/.local/bin/herdr-declare"
grep -qF '.local/bin' "$HOME/.zprofile" 2>/dev/null || printf '%s\n' 'export PATH="$HOME/.local/bin:$PATH"' >> "$HOME/.zprofile"
herdr --version
herdr-declare --version
"#;

pub fn run_step(d: &dyn Driver, vm: &str, step: &Step, s: &ProvisionSpec) -> Result<()> {
    let argv = if step.id == "homebrew" {
        zsh(HOMEBREW_SCRIPT, &[])
    } else if let Some(p) = step.id.strip_prefix("brew:") {
        zsh(BREW_SCRIPT, &[p])
    } else if let Some(p) = step.id.strip_prefix("cask:") {
        zsh(CASK_SCRIPT, &[p])
    } else if let Some(p) = step.id.strip_prefix("npm:") {
        zsh("npm install -g \"$1\"", &[p])
    } else if step.id == "herdr" {
        zsh(HERDR_SCRIPT, &[HERDR_DECLARE_REPO])
    } else if let Some(i) = step.id.strip_prefix("run:").and_then(|r| r.split(':').next()).and_then(|i| i.parse::<usize>().ok()) {
        let c = s.run.get(i).ok_or_else(|| Error::msg(format!("no run command {i}")))?;
        zsh(c, &[])
    } else {
        return Err(Error::msg(format!("unknown provision step {}", step.id)));
    };
    let o = d.exec(vm, &argv, None, STEP_TIMEOUT)?;
    if o.ok() {
        return Ok(());
    }
    let e = o.err_str();
    let all: Vec<&str> = e.trim().lines().collect();
    Err(Error::Cmd { what: step.label.clone(), code: o.code, detail: all[all.len().saturating_sub(6)..].join(" | ") })
}
