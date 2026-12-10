//! Once-per-new-VM setup: brew, casks, npm, herdr, run commands (Linux guests: apt, Homebrew on Linux, gopass,
//! Claude Code, herdr). Each step is one `tart exec`; the step ids are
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
    /// An `os: linux` guest: Debian packages via apt, Homebrew under /home/linuxbrew, bash instead of zsh.
    pub linux: bool,
    /// Debian packages (Linux only).
    pub apt: Vec<String>,
    /// Install Claude Code with the native installer (Linux only; macOS gets it through npm).
    pub claude: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Recorded in state.json, e.g. `brew:gh`, `npm:@anthropic-ai/claude-code`, `herdr`, `run:0`.
    pub id: String,
    pub label: String,
}

/// Steps in order. brew first (also what herdr needs), then npm, herdr, then the manifest's commands.
pub fn steps(s: &ProvisionSpec) -> Vec<Step> {
    if s.linux {
        return linux_steps(s);
    }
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

/// Packages the Linux steps themselves rely on, added to the declared apt list when missing.
fn linux_apt(s: &ProvisionSpec, need_brew: bool) -> Vec<String> {
    let mut want: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !want.iter().any(|w| w == p) {
            want.push(p.into());
        }
    };
    if need_brew {
        // what the Homebrew installer asks for, and a C toolchain for `cargo build`
        for p in ["build-essential", "procps", "curl", "file", "git"] {
            add(p);
        }
    }
    if s.herdr || s.claude || s.secrets {
        for p in ["curl", "ca-certificates"] {
            add(p);
        }
    }
    if s.herdr {
        add("git");
    }
    if s.secrets {
        add("age");
    }
    if s.moshi {
        add("mosh");
    }
    for p in &s.apt {
        add(p);
    }
    want
}

/// Linux order: apt, Homebrew (when anything needs it), brew, npm, gopass, Claude Code, herdr, run commands.
fn linux_steps(s: &ProvisionSpec) -> Vec<Step> {
    let mut v = Vec::new();
    let need_brew = s.homebrew || s.herdr || s.moshi || !s.brew.is_empty() || !s.npm.is_empty();
    let apt = linux_apt(s, need_brew);
    if !apt.is_empty() {
        v.push(Step { id: "apt:update".into(), label: "apt-get update".into() });
    }
    for p in apt {
        v.push(Step { id: format!("apt:{p}"), label: format!("apt-get install {p}") });
    }
    if need_brew {
        v.push(Step { id: "homebrew".into(), label: "install Homebrew (Linux)".into() });
    }
    let mut brew: Vec<String> = s.brew.clone();
    if !s.npm.is_empty() && !brew.iter().any(|b| b == "node") {
        brew.insert(0, "node".into());
    }
    // mosh comes from apt on Linux; moshi-hook only from its tap
    if s.moshi && !brew.iter().any(|b| b == crate::moshi::FORMULA) {
        brew.push(crate::moshi::FORMULA.into());
    }
    for p in brew {
        v.push(Step { id: format!("brew:{p}"), label: format!("brew install {p}") });
    }
    for p in &s.npm {
        v.push(Step { id: format!("npm:{p}"), label: format!("npm install -g {p}") });
    }
    if s.secrets {
        v.push(Step { id: "gopass".into(), label: "install gopass (release .deb)".into() });
    }
    if s.claude {
        v.push(Step { id: "claude".into(), label: "install Claude Code (native installer)".into() });
    }
    if s.herdr {
        v.push(Step { id: "herdr".into(), label: "install herdr and build herdr-declare".into() });
    }
    for (i, c) in s.run.iter().enumerate() {
        let short: String = c.chars().take(60).collect();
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

const ENV_LINUX: &str = "export PATH=/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin:$HOME/.local/bin:$HOME/.cargo/bin:$PATH HOMEBREW_NO_AUTO_UPDATE=1 HOMEBREW_NO_ENV_HINTS=1 NONINTERACTIVE=1; ";

/// A login bash on a Linux guest (Ubuntu has no zsh), the script as one argv word, values as positional parameters.
/// The script runs in a subshell: with `set -e` in the login shell itself, its logout handling turns `exit 0` into 1.
fn bash(script: &str, args: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = ["/bin/bash", "-lc", &format!("{ENV_LINUX}(\n{script}\n)"), "hd-provision"].map(String::from).to_vec();
    a.extend(args.iter().map(|s| s.to_string()));
    a
}

const APT_UPDATE_SCRIPT: &str = "sudo -n env DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 update -q\n";

/// `$1` is a Debian package. `gh` is in Ubuntu 24.04's universe; when a release has no candidate for it, GitHub's
/// own apt repository goes in first.
const APT_SCRIPT: &str = r#"set -e
dpkg -s "$1" >/dev/null 2>&1 && exit 0
if [ "$1" = gh ] && ! apt-cache policy gh 2>/dev/null | grep -q 'Candidate: [0-9]'; then
  sudo -n mkdir -p -m 755 /etc/apt/keyrings
  curl -fsSL https://cli.github.com/packages/githubcli-archive-keyring.gpg | sudo -n tee /etc/apt/keyrings/githubcli-archive-keyring.gpg >/dev/null
  sudo -n chmod go+r /etc/apt/keyrings/githubcli-archive-keyring.gpg
  echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/githubcli-archive-keyring.gpg] https://cli.github.com/packages stable main" | sudo -n tee /etc/apt/sources.list.d/github-cli.list >/dev/null
  sudo -n env DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 update -q
fi
sudo -n env DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 install -y -q "$1"
"#;

const HOMEBREW_LINUX_SCRIPT: &str = r#"set -e
b=/home/linuxbrew/.linuxbrew/bin/brew
if [ ! -x "$b" ]; then
  /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)"
fi
# Homebrew goes AFTER the system dirs: on Linux the distro's toolchain (pkg-config, cargo, compilers) must win, or
# builds against apt libraries (WebKitGTK and the like) cannot find them. `brew shellenv` would prepend.
line='export PATH="$PATH:/home/linuxbrew/.linuxbrew/bin:/home/linuxbrew/.linuxbrew/sbin"   # herdr-declare: brew after system'
sed -i '/brew shellenv/d' "$HOME/.profile" 2>/dev/null || true
grep -qF 'herdr-declare: brew after system' "$HOME/.profile" 2>/dev/null || printf '%s\n' "$line" >> "$HOME/.profile"
"$b" --version
"#;

/// gopass has no apt package new enough for the age backend: the latest release .deb for this architecture.
const GOPASS_LINUX_SCRIPT: &str = r#"set -e
command -v gopass >/dev/null 2>&1 && { gopass --version | head -n 1; exit 0; }
arch="$(dpkg --print-architecture)"
url="$(curl -fsSL https://api.github.com/repos/gopasspw/gopass/releases/latest | grep -o 'https://[^"]*_linux_'"$arch"'\.deb' | head -n 1)"
[ -n "$url" ] || { echo "no gopass .deb for $arch in the latest release" >&2; exit 1; }
tmp="$(mktemp -d)"; chmod 755 "$tmp"; trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/gopass.deb" "$url"
sudo -n env DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=600 install -y -q "$tmp/gopass.deb"
gopass --version | head -n 1
"#;

const CLAUDE_LINUX_SCRIPT: &str = r#"set -e
if ! command -v claude >/dev/null 2>&1; then
  curl -fsSL https://claude.ai/install.sh | bash
fi
grep -qF '.local/bin' "$HOME/.profile" 2>/dev/null || printf '%s
' 'export PATH="$HOME/.local/bin:$PATH"' >> "$HOME/.profile"
claude --version
"#;

/// The same as `HERDR_SCRIPT` with Homebrew on Linux and ~/.profile. herdr-declare is built in the guest (rust from
/// brew, a C toolchain from apt): no cross-compiled binary has to be shipped from the Mac.
const HERDR_LINUX_SCRIPT: &str = r#"set -e
brew list herdr >/dev/null 2>&1 || brew install herdr
command -v cargo >/dev/null || brew install rust
d="$HOME/herdr-declare"
if [ -d "$d/.git" ]; then git -C "$d" pull --ff-only; else git clone "$1" "$d"; fi
(cd "$d" && cargo build --release)
mkdir -p "$HOME/.local/bin"
ln -sf "$d/target/release/herdr-declare" "$HOME/.local/bin/herdr-declare"
grep -qF '.local/bin' "$HOME/.profile" 2>/dev/null || printf '%s
' 'export PATH="$HOME/.local/bin:$PATH"' >> "$HOME/.profile"
herdr integration install claude
herdr --version
herdr-declare --version
"#;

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
herdr integration install claude
herdr --version
herdr-declare --version
"#;

fn linux_argv(step: &Step, s: &ProvisionSpec) -> Result<Vec<String>> {
    Ok(if step.id == "apt:update" {
        bash(APT_UPDATE_SCRIPT, &[])
    } else if let Some(p) = step.id.strip_prefix("apt:") {
        bash(APT_SCRIPT, &[p])
    } else if step.id == "homebrew" {
        bash(HOMEBREW_LINUX_SCRIPT, &[])
    } else if let Some(p) = step.id.strip_prefix("brew:") {
        bash(BREW_SCRIPT, &[p])
    } else if let Some(p) = step.id.strip_prefix("npm:") {
        bash("npm install -g \"$1\"", &[p])
    } else if step.id == "gopass" {
        bash(GOPASS_LINUX_SCRIPT, &[])
    } else if step.id == "claude" {
        bash(CLAUDE_LINUX_SCRIPT, &[])
    } else if step.id == "herdr" {
        bash(HERDR_LINUX_SCRIPT, &[HERDR_DECLARE_REPO])
    } else if let Some(i) = step.id.strip_prefix("run:").and_then(|r| r.split(':').next()).and_then(|i| i.parse::<usize>().ok()) {
        bash(s.run.get(i).ok_or_else(|| Error::msg(format!("no run command {i}")))?, &[])
    } else {
        return Err(Error::msg(format!("unknown provision step {}", step.id)));
    })
}

pub fn run_step(d: &dyn Driver, vm: &str, step: &Step, s: &ProvisionSpec) -> Result<()> {
    let argv = if s.linux {
        linux_argv(step, s)?
    } else if step.id == "homebrew" {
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
