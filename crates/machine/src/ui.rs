//! Declarative UI automation for a VM, in the manner of Packer's `boot_command`: named sequences of steps that
//! drive the guest's screen from the HOST over the hypervisor VNC display (see `vnc`), and read it back with OCR
//! (see `ocr`). Needed where the guest offers no accessibility tree and no scripting without privacy prompts
//! (Apple's sign-in screens).
//!
//! Safety: a `type_secret` step must come straight after a `click_text` step or an `exact` `wait_text` step, so a
//! secret is only typed once the screen it belongs to has been seen (a loose substring match cannot gate it). The secret value is read from the host's gopass, goes to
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

/// Which of several matches of a text a step uses.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Pick {
    /// First in reading order (top to bottom, the OCR order).
    #[default]
    First,
    Last,
    /// The match lowest on the screen.
    Lowest,
    /// The match highest on the screen.
    Highest,
}

impl Pick {
    pub fn parse(s: &str) -> Option<Pick> {
        match s {
            "first" => Some(Pick::First),
            "last" => Some(Pick::Last),
            "lowest" => Some(Pick::Lowest),
            "highest" => Some(Pick::Highest),
            _ => None,
        }
    }
}

/// How a text step matches the screen.
#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
pub struct Match {
    /// The whole OCR line equals the text (case-insensitive, trimmed), instead of containing it.
    pub exact: bool,
    /// The n-th match in reading order, 1-based. Excludes `pick`.
    pub nth: Option<usize>,
    pub pick: Pick,
    /// Fail the step at once when this text is visible.
    pub not_text: Option<String>,
    /// click_text only: click this many pixels right (x) and down (y) of the text, for unlabeled controls
    /// next to a label (a switch on the right of an app name).
    pub offset: Option<(i32, i32)>,
}

impl Match {
    /// The hit this step wants for `text`, if the screen has it.
    pub fn find(&self, screen: &crate::ocr::Screen, text: &str) -> Option<crate::ocr::Hit> {
        let mut hits = screen.find_all(text, self.exact);
        if let Some(n) = self.nth {
            return (n >= 1 && n <= hits.len()).then(|| hits.swap_remove(n - 1));
        }
        match self.pick {
            Pick::First => hits.into_iter().next(),
            Pick::Last => hits.pop(),
            Pick::Lowest => hits.into_iter().reduce(|a, b| if b.y > a.y { b } else { a }),
            Pick::Highest => hits.into_iter().reduce(|a, b| if b.y < a.y { b } else { a }),
        }
    }

    /// The guard text, when it is on screen.
    pub fn guard(&self, screen: &crate::ocr::Screen) -> Option<String> {
        let g = self.not_text.as_deref()?;
        (!screen.find_all(g, self.exact).is_empty()).then(|| g.to_string())
    }

    fn suffix(&self) -> String {
        let mut o = Vec::new();
        if self.exact {
            o.push("exact".to_string());
        }
        if let Some(n) = self.nth {
            o.push(format!("nth {n}"));
        }
        if self.pick != Pick::First {
            o.push(format!("pick {:?}", self.pick).to_lowercase());
        }
        if let Some(g) = &self.not_text {
            o.push(format!("not_text {g:?}"));
        }
        if let Some((dx, dy)) = self.offset {
            o.push(format!("offset {dx},{dy}"));
        }
        if o.is_empty() { String::new() } else { format!(" ({})", o.join(", ")) }
    }
}

/// A variable name for `ask`/`type_var` (also a file name under `answers/`).
pub fn valid_var(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// A URL, a bundle id or an app path, opened in the guest with `open`.
    Open(String),
    WaitText { text: String, m: Match, timeout_ms: u64 },
    ClickText { text: String, m: Match, timeout_ms: u64 },
    /// A key or chord: `enter`, `cmd+a`.
    Key(String),
    /// A literal, non-secret text.
    Type(String),
    /// The name of a secret in the machine's secrets (read from the host's gopass).
    TypeSecret(String),
    WaitMs(u64),
    Notify(String),
    ExpectTextAny { texts: Vec<String>, m: Match, timeout_ms: u64 },
    /// Ask the human for a value (a 2FA code) and keep it in memory under `into` for a later `type_var`.
    Ask { prompt: String, into: String, timeout_ms: u64 },
    /// Type the value an earlier `ask` collected. Never logged.
    TypeVar(String),
}

impl Step {
    /// A description for messages. Never carries typed text.
    pub fn label(&self) -> String {
        match self {
            Step::Open(t) => format!("open {t}"),
            Step::WaitText { text, m, .. } => format!("wait_text {text:?}{}", m.suffix()),
            Step::ClickText { text, m, .. } => format!("click_text {text:?}{}", m.suffix()),
            Step::Key(k) => format!("key {k}"),
            Step::Type(t) => format!("type ({} characters)", t.chars().count()),
            Step::TypeSecret(n) => format!("type_secret {n}"),
            Step::WaitMs(ms) => format!("wait {ms}ms"),
            Step::Notify(_) => "notify".to_string(),
            Step::ExpectTextAny { texts, m, .. } => format!("expect_text_any {texts:?}{}", m.suffix()),
            Step::Ask { into, .. } => format!("ask into {into}"),
            Step::TypeVar(n) => format!("type_var {n}"),
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct Sequence {
    pub name: String,
    pub run: RunMode,
    /// Guest shell command: exit 0 means the work is already done, skip the sequence.
    pub check: Option<String>,
    /// Runs on `machine up` right after boot, before the guest answers `exec` (a fresh install with no guest agent
    /// or ssh yet). Its `check` is skipped while exec is not up, and `open` steps cannot be used.
    pub before_exec: bool,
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

pub const SECRET_RULE: &str = "type_secret must come right after a click_text step or a wait_text step with exact: true (so the secret is only typed once the expected screen is confirmed, never on a loose substring match)";

/// May this step directly precede a `type_secret`?
pub fn gates_secret(prev: &Step) -> bool {
    match prev {
        Step::ClickText { .. } => true,
        Step::WaitText { m, .. } => m.exact,
        _ => false,
    }
}

/// Problems with a step list (empty when fine), each naming the step number.
pub fn validate_steps(steps: &[Step]) -> Vec<String> {
    let mut e = Vec::new();
    for (i, s) in steps.iter().enumerate() {
        if matches!(s, Step::TypeSecret(_)) {
            let ok = i > 0 && gates_secret(&steps[i - 1]);
            if !ok {
                e.push(format!("step {}: {SECRET_RULE}", i + 1));
            }
        }
        if let Step::TypeVar(n) = s
            && !steps[..i].iter().any(|p| matches!(p, Step::Ask { into, .. } if into == n))
        {
            e.push(format!("step {}: type_var {n} has no earlier ask into {n}", i + 1));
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
    } else if target.contains(':') || target.starts_with('/') || target.starts_with("~/") {
        // a URL (any scheme) or a path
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

/// Where an answer for `var` is looked for (and written by `machine answer`): `<state dir>/machines/<vm>/answers/<var>`.
pub fn answer_path(tart: &Tart, vm: &str, var: &str) -> PathBuf {
    tart.vm_dir(vm).join("answers").join(var)
}

/// Write an answer the way `ask` expects it: dir 0700, file 0600, replaced atomically.
pub fn write_answer(tart: &Tart, vm: &str, var: &str, value: &str) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    if !valid_var(var) {
        return Err(Error::msg(format!("{var:?} is not a variable name (letters, digits, - and _)")));
    }
    check_typeable(value)?;
    let p = answer_path(tart, vm, var);
    let dir = p.parent().expect("answers dir");
    std::fs::create_dir_all(dir).map_err(|e| Error::msg(format!("cannot create {}: {e}", dir.display())))?;
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    let tmp = dir.join(format!(".{var}.tmp"));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp).map_err(|e| Error::msg(format!("cannot write the answer: {e}")))?;
    f.write_all(value.as_bytes()).map_err(|e| Error::msg(format!("cannot write the answer: {e}")))?;
    drop(f);
    std::fs::rename(&tmp, &p).map_err(|e| Error::msg(format!("cannot write the answer: {e}")))?;
    Ok(p)
}

fn check_typeable(v: &str) -> Result<()> {
    if v.is_empty() || !v.chars().all(|c| (' '..='~').contains(&c)) {
        return Err(Error::msg("the answer must be a non-empty string of printable ASCII"));
    }
    Ok(())
}

/// One line from the terminal with echo off.
pub fn read_hidden(prompt: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    use std::os::fd::AsRawFd;
    let fd = std::io::stdin().as_raw_fd();
    // SAFETY: plain termios calls on stdin's fd with a zeroed struct that tcgetattr fills.
    let saved = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(fd, &mut t) != 0 {
            return Err(Error::msg("cannot read the terminal settings"));
        }
        t
    };
    let mut quiet = saved;
    quiet.c_lflag &= !libc::ECHO;
    eprint!("{prompt}: ");
    let _ = std::io::stderr().flush();
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
    let mut line = String::new();
    let r = std::io::stdin().lock().read_line(&mut line);
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &saved) };
    eprintln!();
    r.map_err(|e| Error::msg(format!("cannot read the answer: {e}")))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Get a value from the human. On a terminal: a hidden prompt. Otherwise: a `moshi-hook` message (when moshi is
/// declared) and a poll of `answers/<var>` up to the timeout. The answer file is deleted as soon as it is read and
/// the value is never logged.
fn ask(env: &UiEnv, prompt: &str, var: &str, timeout_ms: u64, say: &mut dyn FnMut(&str)) -> Result<String> {
    use std::io::IsTerminal;
    let path = answer_path(env.tart, env.vm, var);
    // an old answer must not satisfy this ask
    let _ = std::fs::remove_file(&path);
    if std::io::stdin().is_terminal() {
        let v = read_hidden(prompt)?;
        check_typeable(&v)?;
        return Ok(v);
    }
    let cmd = format!("herdr-declare machine answer {} {var} <value>", env.vm);
    notify(env, &format!("{prompt}. Reply with: {cmd}"), say);
    say(&format!("waiting for an answer: {prompt}"));
    say(&format!("run: {cmd}"));
    let t0 = Instant::now();
    loop {
        if let Ok(v) = std::fs::read_to_string(&path) {
            let _ = std::fs::remove_file(&path);
            let v = v.trim_end_matches(['\r', '\n']).to_string();
            check_typeable(&v)?;
            say("answer received");
            return Ok(v);
        }
        if t0.elapsed() >= Duration::from_millis(timeout_ms) {
            return Err(Error::Timeout(format!("no answer for {var} within {}s", timeout_ms / 1000)));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Run one sequence from its first step. The first failing step stops it with an error that names the step; a
/// failed screen wait also saves a screenshot (0600) under the machine's state dir.
pub fn run(env: &UiEnv, seq: &Sequence, say: &mut dyn FnMut(&str)) -> Result<()> {
    let problems = validate_steps(&seq.steps);
    if !problems.is_empty() {
        return Err(Error::msg(format!("ui {}: {}", seq.name, problems.join("; "))));
    }
    let mut s = Session { env, vnc: None };
    // values from `ask`, in memory only, until a `type_var` uses them
    let mut vars: std::collections::HashMap<String, String> = std::collections::HashMap::new();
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
            Step::WaitText { text, m, timeout_ms } | Step::ClickText { text, m, timeout_ms } => {
                let click = matches!(step, Step::ClickText { .. });
                let t0 = Instant::now();
                loop {
                    let screen = s.look().map_err(|e| fail(e.to_string()))?;
                    if let Some(g) = m.guard(&screen) {
                        return Err(fail(failed_wait(env, seq, n, &mut s, &format!("not_text {g:?} is on screen"))));
                    }
                    if let Some(hit) = m.find(&screen, text) {
                        if click {
                            let (dx, dy) = m.offset.unwrap_or((0, 0));
                            let (x, y) = ((hit.x + dx as f64).round().clamp(0.0, 65535.0) as u16, (hit.y + dy as f64).round().clamp(0.0, 65535.0) as u16);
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
            Step::ExpectTextAny { texts, m, timeout_ms } => {
                let t0 = Instant::now();
                loop {
                    let screen = s.look().map_err(|e| fail(e.to_string()))?;
                    if let Some(g) = m.guard(&screen) {
                        return Err(fail(failed_wait(env, seq, n, &mut s, &format!("not_text {g:?} is on screen"))));
                    }
                    if let Some(t) = texts.iter().find(|t| m.find(&screen, t).is_some()) {
                        say(&format!("saw {t:?}"));
                        break;
                    }
                    if t0.elapsed() >= Duration::from_millis(*timeout_ms) {
                        return Err(fail(failed_wait(env, seq, n, &mut s, &format!("none of the texts seen within {}s", timeout_ms / 1000))));
                    }
                    std::thread::sleep(POLL);
                }
            }
            Step::Ask { prompt, into, timeout_ms } => {
                let v = ask(env, prompt, into, *timeout_ms, say).map_err(|e| fail(e.to_string()))?;
                vars.insert(into.clone(), v);
            }
            Step::TypeVar(name) => {
                let value = vars.remove(name).ok_or_else(|| fail(format!("no value for {name} (an earlier ask into {name} is needed)")))?;
                s.with(|v| v.type_text(&value)).map_err(|e| fail(e.to_string()))?;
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
