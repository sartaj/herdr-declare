//! Declarative UI automation for a VM, in the manner of Packer's `boot_command`: named sequences of steps that
//! drive the guest's screen from the HOST over the hypervisor VNC display (see `vnc`), and read it back with OCR
//! (see `ocr`). Needed where the guest offers no accessibility tree and no scripting without privacy prompts
//! (Apple's sign-in screens).
//!
//! Safety: a `type_secret` step must come straight after a `wait_text` or `click_text` step, so a secret is only
//! typed once the screen it belongs to has been seen. The secret value is read from the host's gopass, goes to
//! the VNC socket as key events, and appears in no argv, log line, error or screenshot name.
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::tart::Tart;
use crate::vnc::{self, Vnc};
use crate::{Driver, Error, Result};

pub const DEFAULT_TIMEOUT_MS: u64 = 60_000;
const POLL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum RunMode {
    /// On `machine up`, until it has completed once (recorded in state).
    Once,
    /// On every `machine up`.
    Always,
    /// Only with `machine ui <machine> <sequence>`.
    Manual,
}

impl RunMode {
    pub fn parse(s: &str) -> Option<RunMode> {
        match s {
            "once" => Some(RunMode::Once),
            "always" => Some(RunMode::Always),
            "manual" => Some(RunMode::Manual),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            RunMode::Once => "once",
            RunMode::Always => "always",
            RunMode::Manual => "manual",
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// A URL, a bundle id or an app path, opened in the guest with `open`.
    Open(String),
    WaitText { text: String, timeout_ms: u64 },
    ClickText { text: String, timeout_ms: u64 },
    /// A key or chord: `enter`, `cmd+a`.
    Key(String),
    /// A literal, non-secret text.
    Type(String),
    /// The name of a secret in the machine's secrets (read from the host's gopass).
    TypeSecret(String),
    WaitMs(u64),
    Notify(String),
    ExpectTextAny { texts: Vec<String>, timeout_ms: u64 },
}

impl Step {
    /// A description for messages. Never carries typed text.
    pub fn label(&self) -> String {
        match self {
            Step::Open(t) => format!("open {t}"),
            Step::WaitText { text, .. } => format!("wait_text {text:?}"),
            Step::ClickText { text, .. } => format!("click_text {text:?}"),
            Step::Key(k) => format!("key {k}"),
            Step::Type(t) => format!("type ({} characters)", t.chars().count()),
            Step::TypeSecret(n) => format!("type_secret {n}"),
            Step::WaitMs(ms) => format!("wait {ms}ms"),
            Step::Notify(_) => "notify".to_string(),
            Step::ExpectTextAny { texts, .. } => format!("expect_text_any {texts:?}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Sequence {
    pub name: String,
    pub run: RunMode,
    /// Guest shell command: exit 0 means the work is already done, skip the sequence.
    pub check: Option<String>,
    pub steps: Vec<Step>,
}

/// `500ms`, `2s`, `3m` in milliseconds.
pub fn parse_duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let (n, mult) = if let Some(n) = s.strip_suffix("ms") {
        (n, 1)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1000)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000)
    } else {
        return None;
    };
    n.parse::<u64>().ok().filter(|n| *n > 0).map(|n| n * mult)
}

/// Problems with a step list (empty when fine), each naming the step number.
pub fn validate_steps(steps: &[Step]) -> Vec<String> {
    let mut e = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        if matches!(s, Step::TypeSecret(_)) {
            let ok = i > 0 && matches!(steps[i - 1], Step::WaitText { .. } | Step::ClickText { .. });
            if !ok {
                e.push(format!("step {}: type_secret must come right after a wait_text or click_text step (so the secret is only typed once the expected screen is confirmed)", i + 1));
            }
        }
        if let Step::Key(k) = s
            && let Err(why) = vnc::parse_chord(k)
        {
            e.push(format!("step {}: key {k}: {why}", i + 1));
        }
    }
    e
}

/// What a sequence needs to know about its machine.
pub struct UiEnv<'a> {
    pub tart: &'a Tart,
    pub vm: &'a str,
    /// The secrets sub-store prefix (`herdr-vm/<machine>`): `type_secret` reads `<prefix>/<name>`.
    pub secrets_prefix: Option<&'a str>,
    /// Send `notify` through `moshi-hook` in the guest.
    pub moshi: bool,
}

struct Session<'a> {
    env: &'a UiEnv<'a>,
    vnc: Option<Vnc>,
}

impl Session<'_> {
    fn conn(&mut self) -> Result<&mut Vnc> {
        if self.vnc.is_none() {
            self.vnc = Some(self.env.tart.vnc(self.env.vm)?);
        }
        Ok(self.vnc.as_mut().expect("just set"))
    }

    /// Run `f` on the connection; on a socket error reconnect once and retry.
    fn with<T>(&mut self, mut f: impl FnMut(&mut Vnc) -> Result<T>) -> Result<T> {
        match f(self.conn()?) {
            Ok(v) => Ok(v),
            Err(_) => {
                self.vnc = None;
                f(self.conn()?)
            }
        }
    }

    fn png(&mut self) -> Result<Vec<u8>> {
        self.with(|v| v.screenshot_png())
    }

    fn look(&mut self) -> Result<crate::ocr::Screen> {
        let png = self.png()?;
        crate::ocr::read(&png)
    }
}

fn save_shot(env: &UiEnv, seq: &str, step: usize, png: &[u8]) -> Option<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = env.tart.vm_dir(env.vm).join("shots");
    std::fs::create_dir_all(&dir).ok()?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let ts = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let p = dir.join(format!("{seq}-step{step}-{ts}.png"));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p).ok()?;
    f.write_all(png).ok()?;
    Some(p)
}

/// Does the sequence's `check` pass in the guest (exit 0 = already done)? False when there is none.
pub fn check_passes(env: &UiEnv, seq: &Sequence) -> Result<bool> {
    let Some(c) = &seq.check else { return Ok(false) };
    let argv: Vec<String> = ["/bin/sh", "-c", c].map(String::from).to_vec();
    let o = env.tart.exec(env.vm, &argv, None, Duration::from_secs(60))?;
    Ok(o.ok())
}

fn open_argv(target: &str) -> Vec<String> {
    let is_bundle_id = !target.contains('/') && !target.contains(':') && target.contains('.') && !target.ends_with(".app");
    if is_bundle_id {
        vec!["open".into(), "-b".into(), target.into()]
    } else if target.contains("://") || (target.contains(':') && !target.starts_with('/')) {
        vec!["open".into(), target.into()]
    } else if target.starts_with('/') || target.starts_with("~/") {
        vec!["open".into(), target.into()]
    } else {
        vec!["open".into(), "-a".into(), target.into()]
    }
}

fn notify(env: &UiEnv, msg: &str, say: &mut dyn FnMut(&str)) {
    if env.moshi {
        let argv: Vec<String> = [
            "/bin/bash",
            "-c",
            "export PATH=/opt/homebrew/bin:/usr/local/bin:$PATH; moshi-hook notify --strict --source herdr-declare --title 'UI step'",
            "hd-guest",
        ]
        .map(String::from)
        .to_vec();
        match env.tart.exec(env.vm, &argv, Some(msg.as_bytes()), Duration::from_secs(60)) {
            Ok(o) if o.ok() => {
                say("notified through moshi-hook");
                return;
            }
            _ => say("moshi-hook notify failed, printing instead"),
        }
    }
    say(&format!("NOTIFY: {msg}"));
}

/// Run one sequence from its first step. The first failing step stops it with an error that names the step; a
/// failed screen wait also saves a screenshot (0600) under the machine's state dir.
pub fn run(env: &UiEnv, seq: &Sequence, say: &mut dyn FnMut(&str)) -> Result<()> {
    let problems = validate_steps(&seq.steps);
    if !problems.is_empty() {
        return Err(Error::msg(format!("ui {}: {}", seq.name, problems.join("; "))));
    }
    let mut s = Session { env, vnc: None };
    let total = seq.steps.len();
    for (i, step) in seq.steps.iter().enumerate() {
        let n = i + 1;
        let fail = |why: String| Error::msg(format!("ui {} stopped at step {n}/{total} ({}): {why}", seq.name, step.label()));
        say(&format!("step {n}/{total}: {}", step.label()));
        match step {
            Step::Open(t) => {
                let o = env.tart.exec(env.vm, &open_argv(t), None, Duration::from_secs(60)).map_err(|e| fail(e.to_string()))?;
                if !o.ok() {
                    return Err(fail(format!("open exited {}: {}", o.code, o.err_str().trim())));
                }
            }
            Step::WaitText { text, timeout_ms } | Step::ClickText { text, timeout_ms } => {
                let click = matches!(step, Step::ClickText { .. });
                let t0 = Instant::now();
                loop {
                    let screen = s.look().map_err(|e| fail(e.to_string()))?;
                    if let Some(hit) = screen.find(text) {
                        if click {
                            let (x, y) = (hit.x.round().clamp(0.0, 65535.0) as u16, hit.y.round().clamp(0.0, 65535.0) as u16);
                            s.with(|v| v.click(x, y)).map_err(|e| fail(e.to_string()))?;
                            say(&format!("clicked at ({x}, {y})"));
                            std::thread::sleep(Duration::from_millis(400));
                        }
                        break;
                    }
                    if t0.elapsed() >= Duration::from_millis(*timeout_ms) {
                        return Err(fail(failed_wait(env, seq, n, &mut s, &format!("text not seen within {}s", timeout_ms / 1000))));
                    }
                    std::thread::sleep(POLL);
                }
            }
            Step::ExpectTextAny { texts, timeout_ms } => {
                let t0 = Instant::now();
                loop {
                    let screen = s.look().map_err(|e| fail(e.to_string()))?;
                    if let Some(t) = texts.iter().find(|t| screen.find(t).is_some()) {
                        say(&format!("saw {t:?}"));
                        break;
                    }
                    if t0.elapsed() >= Duration::from_millis(*timeout_ms) {
                        return Err(fail(failed_wait(env, seq, n, &mut s, &format!("none of the texts seen within {}s", timeout_ms / 1000))));
                    }
                    std::thread::sleep(POLL);
                }
            }
            Step::Key(k) => {
                let chord = vnc::parse_chord(k).map_err(&fail)?;
                s.with(|v| v.press(&chord)).map_err(|e| fail(e.to_string()))?;
                std::thread::sleep(Duration::from_millis(250));
            }
            Step::Type(t) => {
                s.with(|v| v.type_text(t)).map_err(|e| fail(e.to_string()))?;
            }
            Step::TypeSecret(name) => {
                let prefix = env.secrets_prefix.ok_or_else(|| fail("the machine declares no secrets".into()))?;
                let path = format!("{prefix}/{name}");
                let value = crate::secrets::get_secret(&path)
                    .map_err(|e| fail(format!("cannot read {path} from gopass ({e})")))?
                    .ok_or_else(|| fail(format!("{path} is not in the host's gopass")))?;
                s.with(|v| v.type_text(&value)).map_err(|e| fail(e.to_string()))?;
                drop(value);
            }
            Step::WaitMs(ms) => std::thread::sleep(Duration::from_millis(*ms)),
            Step::Notify(m) => notify(env, m, say),
        }
    }
    say("done");
    Ok(())
}

/// The failure text of a wait: where the screenshot went.
fn failed_wait(env: &UiEnv, seq: &Sequence, step: usize, s: &mut Session, what: &str) -> String {
    match s.png().ok().and_then(|png| save_shot(env, &seq.name, step, &png)) {
        Some(p) => format!("{what}; screenshot saved to {}", p.display()),
        None => format!("{what}; no screenshot could be taken"),
    }
}
