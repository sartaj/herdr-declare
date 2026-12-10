//! Declared VMs ("machines"): the top-level `machines:` key and `machine:` on agents.
//! Not to be confused with `machine.rs`, which is the host the manifest loads on.
use indexmap::IndexMap;
use regex::Regex;
use std::collections::HashSet;
use std::sync::OnceLock;

use crate::node::{Key, Node, NodeKind};
use crate::raw::loop_name_re;

type Map_ = IndexMap<Key, Node>;

pub const VM_DRIVERS: [&str; 1] = ["tart"];
pub const VM_KEYS: [&str; 17] =
    ["driver", "os", "image", "cpu", "memory", "disk", "display", "network", "vnc_port", "dirs", "provision", "secrets", "android", "moshi", "guest", "ui", "ssh_user"];
const PROVISION_KEYS: [&str; 7] = ["brew", "npm", "run", "herdr", "casks", "homebrew", "apt"];
const OSES: [&str; 2] = ["macos", "linux"];
const GUEST_KEYS: [&str; 10] =
    ["hostname", "admin_password", "ssh", "ssh_pubkey", "screensharing", "claude_preseed", "herdr_at_boot", "tcc", "browser", "auto_login"];
const BROWSER_KEYS: [&str; 4] = ["app", "profile", "cdp_port", "logins"];
const LOGIN_KEYS: [&str; 3] = ["site", "user", "password"];
const TCC_KEYS: [&str; 3] = ["client", "services", "target"];
/// Grantable privacy services (the `kTCCService` suffix).
pub const TCC_SERVICES: [&str; 8] =
    ["ScreenCapture", "Accessibility", "AppleEvents", "ListenEvent", "PostEvent", "SystemPolicyAllFiles", "Camera", "Microphone"];
const SECRETS_KEYS: [&str; 5] = ["provider", "prefix", "names", "env_vars", "files"];
const MOSHI_KEYS: [&str; 5] = ["pair_token", "hooks", "host_access", "name", "deliver"];
const SECRET_PROVIDERS: [&str; 1] = ["gopass"];
const DISPLAYS: [&str; 3] = ["vnc", "vnc-hypervisor", "none"];
/// Apple's license, and the Virtualization framework, allow two macOS VMs per Mac.
pub const MAX_MACOS_VMS: usize = 2;

fn size_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[1-9][0-9]*[MG]$").unwrap())
}
fn secret_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").unwrap())
}
fn env_name_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap())
}
fn hook_target_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[a-z][a-z0-9-]*$").unwrap())
}
fn hostname_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9-]{0,62}$").unwrap())
}
fn cask_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._@+/-]*$").unwrap())
}
fn tcc_client_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^([A-Za-z0-9][A-Za-z0-9._-]*|/[A-Za-z0-9._/@+-]+)$").unwrap())
}
fn apt_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[a-z0-9][a-z0-9+.-]*$").unwrap())
}
fn prefix_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/-]*$").unwrap())
}

fn unknown(wh: &str, d: &Map_, allowed: &[&str]) -> Vec<String> {
    let mut ks: Vec<&Key> = d.keys().filter(|k| !k.as_str().is_some_and(|s| allowed.contains(&s))).collect();
    ks.sort_by_key(|k| k.py_str());
    ks.into_iter().map(|k| format!("{wh}: unknown key {}", k.repr())).collect()
}

fn str_list(wh: &str, what: &str, n: &Node, e: &mut Vec<String>) {
    match n.as_seq() {
        Some(s) if s.iter().all(|x| matches!(&x.kind, NodeKind::Str(t) if !t.trim().is_empty())) => {}
        _ => e.push(format!("{wh}: {what} must be a list of non-empty strings")),
    }
}

/// The agent's effective `permission_mode`: its own, else `defaults.launch`.
fn effective_mode(doc: &Node, spec: Option<&Map_>) -> Option<String> {
    let own = spec.and_then(|s| s.get(&Key::s("permission_mode"))).and_then(|n| n.as_str());
    own.or_else(|| doc.get("defaults")?.get("launch")?.get("permission_mode")?.as_str()).map(String::from)
}

fn secrets_errors(wh: &str, n: &Node, e: &mut Vec<String>) {
    let Some(m) = n.as_map() else {
        e.push(format!("{wh}: secrets must be a map"));
        return;
    };
    e.extend(unknown(&format!("{wh}: secrets"), m, &SECRETS_KEYS));
    if let Some(p) = m.get(&Key::s("provider")) {
        if !p.as_str().is_some_and(|p| SECRET_PROVIDERS.contains(&p)) {
            e.push(format!("{wh}: secrets provider must be one of {}, got {}", SECRET_PROVIDERS.join(", "), p.repr()));
        }
    }
    if let Some(p) = m.get(&Key::s("prefix")) {
        if !p.as_str().is_some_and(|p| prefix_re().is_match(p) && !p.contains("..") && !p.ends_with('/')) {
            e.push(format!("{wh}: secrets prefix must be a store path like herdr-vm/name"));
        }
    }
    let mut listed: HashSet<String> = HashSet::new();
    match m.get(&Key::s("names")) {
        None => {}
        Some(n) => match n.as_seq() {
            None => e.push(format!("{wh}: secrets names must be a list of secret names")),
            Some(s) => {
                for x in s {
                    match x.as_str() {
                        Some(t) if secret_name_re().is_match(t) => {
                            if !listed.insert(t.to_string()) {
                                e.push(format!("{wh}: secrets names lists {t} twice"));
                            }
                        }
                        _ => e.push(format!("{wh}: secrets name {} must be letters, digits, . _ -", x.repr())),
                    }
                }
            }
        },
    }
    for (key, key_ok) in [("env_vars", true), ("files", false)] {
        let Some(n) = m.get(&Key::s(key)) else { continue };
        let Some(em) = n.as_map() else {
            e.push(format!("{wh}: secrets {key} must be a map"));
            continue;
        };
        for (k, v) in em {
            let ks = k.py_str();
            if key_ok {
                if !k.as_str().is_some_and(|s| env_name_re().is_match(s)) {
                    e.push(format!("{wh}: secrets env var {ks} is not a valid name"));
                }
            } else if !k.as_str().is_some_and(|s| (s.starts_with("~/") || s.starts_with('/')) && !s.contains("..") && !s.contains('\n')) {
                e.push(format!("{wh}: secrets file {ks} must be an absolute guest path or start with ~/"));
            }
            match v.as_str() {
                Some(s) if listed.contains(s) => {}
                Some(s) => e.push(format!("{wh}: secrets {key} {ks} uses {s}, which is not listed under names")),
                None => e.push(format!("{wh}: secrets {key} {ks} must name a secret")),
            }
        }
    }
}

fn moshi_errors(wh: &str, n: &Node, secrets: Option<&Node>, e: &mut Vec<String>) {
    let Some(m) = n.as_map() else {
        e.push(format!("{wh}: moshi must be a map"));
        return;
    };
    e.extend(unknown(&format!("{wh}: moshi"), m, &MOSHI_KEYS));
    let listed: HashSet<&str> = secrets
        .and_then(|s| s.get("names"))
        .and_then(|n| n.as_seq())
        .map(|s| s.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    match m.get(&Key::s("pair_token")).and_then(|t| t.as_str()) {
        None => e.push(format!("{wh}: moshi pair_token must name a secret (the pairing token from the Moshi app)")),
        Some(t) if secrets.is_none() => e.push(format!("{wh}: moshi pair_token {t} needs a secrets block that lists it under names")),
        Some(t) if !listed.contains(t) => e.push(format!("{wh}: moshi pair_token {t} is not listed under secrets names")),
        Some(_) => {}
    }
    if let Some(h) = m.get(&Key::s("hooks")) {
        match h.as_seq() {
            Some(s) if s.iter().all(|x| x.as_str().is_some_and(|t| hook_target_re().is_match(t))) => {}
            _ => e.push(format!("{wh}: moshi hooks must be a list of agent names like claude, codex")),
        }
    }
    if let Some(d) = m.get(&Key::s("deliver")) {
        if !d.as_seq().is_some_and(|s| !s.is_empty() && s.iter().all(|x| x.as_str().is_some_and(|t| !t.is_empty() && !t.contains('\0')))) {
            e.push(format!("{wh}: moshi deliver must be a command as a list of strings (it gets the host link on stdin)"));
        }
    }
    if m.get(&Key::s("host_access")).is_some_and(|b| b.as_bool().is_none()) {
        e.push(format!("{wh}: moshi host_access must be true or false"));
    }
    if let Some(nm) = m.get(&Key::s("name")) {
        if !nm.as_str().is_some_and(|t| !t.trim().is_empty() && t.len() <= 64 && !t.chars().any(char::is_control)) {
            e.push(format!("{wh}: moshi name must be a short display name"));
        }
    }
}

fn browser_errors(wg: &str, n: &Node, secrets: Option<&Node>, e: &mut Vec<String>) {
    let Some(m) = n.as_map() else {
        e.push(format!("{wg} browser must be a map"));
        return;
    };
    e.extend(unknown(&format!("{wg} browser"), m, &BROWSER_KEYS));
    if m.get(&Key::s("app")).and_then(|a| a.as_str()) != Some("google-chrome") {
        e.push(format!("{wg} browser app must be google-chrome (install it with provision casks)"));
    }
    if let Some(p) = m.get(&Key::s("profile")) {
        if !p.as_str().is_some_and(|s| (s.starts_with("~/") || s.starts_with('/')) && !s.contains("..") && s.chars().all(|c| c.is_ascii_alphanumeric() || "._-/~@+".contains(c))) {
            e.push(format!("{wg} browser profile must be a guest path (absolute or ~/...) of letters, digits and . _ - /"));
        }
    }
    if let Some(p) = m.get(&Key::s("cdp_port")) {
        if !p.as_i64().is_some_and(|p| (1024..=65535).contains(&p)) {
            e.push(format!("{wg} browser cdp_port must be a port from 1024 to 65535"));
        }
    }
    if let Some(l) = m.get(&Key::s("logins")) {
        let listed: HashSet<&str> = secrets.and_then(|s| s.get("names")).and_then(|n| n.as_seq()).map(|s| s.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        match l.as_seq() {
            None => e.push(format!("{wg} browser logins must be a list of {{site, user, password}}")),
            Some(items) => {
                if secrets.is_none() && !items.is_empty() {
                    e.push(format!("{wg} browser logins need a secrets block that lists the user and password secrets under names"));
                }
                for it in items {
                    let Some(im) = it.as_map() else {
                        e.push(format!("{wg} browser logins entries must be maps"));
                        continue;
                    };
                    e.extend(unknown(&format!("{wg} browser login"), im, &LOGIN_KEYS));
                    if im.get(&Key::s("site")).and_then(|s| s.as_str()) != Some("google") {
                        e.push(format!("{wg} browser login site must be google"));
                    }
                    for k in ["user", "password"] {
                        match im.get(&Key::s(k)).and_then(|s| s.as_str()) {
                            None => e.push(format!("{wg} browser login {k} must name a secret")),
                            Some(t) if secrets.is_some() && !listed.contains(t) => e.push(format!("{wg} browser login {k} {t} is not listed under secrets names")),
                            Some(_) => {}
                        }
                    }
                }
            }
        }
    }
}

fn guest_errors(wh: &str, n: &Node, secrets: Option<&Node>, linux: bool, e: &mut Vec<String>) {
    let has_secrets = secrets.is_some_and(|s| s.is_map());
    let Some(m) = n.as_map() else {
        e.push(format!("{wh}: guest must be a map"));
        return;
    };
    let wg = format!("{wh}: guest");
    e.extend(unknown(&wg, m, &GUEST_KEYS));
    if linux {
        for k in ["admin_password", "auto_login", "screensharing", "tcc", "browser"] {
            if m.contains_key(&Key::s(k)) {
                e.push(format!("{wg} {k} is macOS only, it cannot be used with os: linux"));
            }
        }
    }
    if let Some(h) = m.get(&Key::s("hostname")) {
        if !h.as_str().is_some_and(|t| hostname_re().is_match(t)) {
            e.push(format!("{wg} hostname must be letters, digits and dashes (at most 63, not starting with a dash)"));
        }
    }
    if let Some(a) = m.get(&Key::s("admin_password")) {
        if a.as_str() != Some("rotate") {
            e.push(format!("{wg} admin_password must be rotate"));
        } else if !has_secrets {
            e.push(format!("{wg} admin_password: rotate needs a secrets block (the new password is kept in gopass under <prefix>/admin-password)"));
        }
    }
    if let Some(a) = m.get(&Key::s("auto_login")) {
        if a.as_bool().is_none() {
            e.push(format!("{wg} auto_login must be true or false"));
        } else if !has_secrets {
            e.push(format!("{wg} auto_login needs a secrets block (the account password is read from <prefix>/admin-password)"));
        }
    }
    if let Some(a) = m.get(&Key::s("ssh")) {
        if a.as_str() != Some("key_only") {
            e.push(format!("{wg} ssh must be key_only"));
        }
    }
    if let Some(k) = m.get(&Key::s("ssh_pubkey")) {
        if !k.as_str().is_some_and(|s| (s.starts_with("~/") || s.starts_with('/')) && !s.contains('\n') && !s.contains("..")) {
            e.push(format!("{wg} ssh_pubkey must be a host path to a public key (absolute or starting with ~/)"));
        }
        if m.get(&Key::s("ssh")).and_then(|a| a.as_str()) != Some("key_only") {
            e.push(format!("{wg} ssh_pubkey only applies with ssh: key_only"));
        }
    }
    if let Some(a) = m.get(&Key::s("screensharing")) {
        // YAML 1.1 reads a bare `off` as false
        if a.as_str() != Some("off") && a.as_bool() != Some(false) {
            e.push(format!("{wg} screensharing must be off"));
        }
    }
    if let Some(b) = m.get(&Key::s("browser")) {
        browser_errors(&wg, b, secrets, e);
    }
    if let Some(t) = m.get(&Key::s("tcc")) {
        match t.as_seq() {
            None => e.push(format!("{wg} tcc must be a list of {{client, services}} entries")),
            Some(items) => {
                for it in items {
                    let Some(im) = it.as_map() else {
                        e.push(format!("{wg} tcc entries must be maps with client and services"));
                        continue;
                    };
                    e.extend(unknown(&format!("{wg} tcc"), im, &TCC_KEYS));
                    if !im.get(&Key::s("client")).and_then(|c| c.as_str()).is_some_and(|c| tcc_client_re().is_match(c)) {
                        e.push(format!("{wg} tcc client must be a bundle id (com.apple.Terminal) or an absolute path without spaces"));
                    }
                    let svcs: Vec<&str> = im.get(&Key::s("services")).and_then(|x| x.as_seq()).map(|x| x.iter().filter_map(|y| y.as_str()).collect()).unwrap_or_default();
                    if svcs.is_empty() || im.get(&Key::s("services")).and_then(|x| x.as_seq()).is_some_and(|x| x.len() != svcs.len()) {
                        e.push(format!("{wg} tcc services must be a non-empty list of: {}", TCC_SERVICES.join(", ")));
                    }
                    for sv in &svcs {
                        if !TCC_SERVICES.contains(sv) {
                            e.push(format!("{wg} tcc service {sv} is unknown (known: {})", TCC_SERVICES.join(", ")));
                        }
                    }
                    if let Some(tg) = im.get(&Key::s("target")) {
                        if !tg.as_str().is_some_and(|c| tcc_client_re().is_match(c)) {
                            e.push(format!("{wg} tcc target must be a bundle id (default com.apple.systemevents)"));
                        }
                        if !svcs.contains(&"AppleEvents") {
                            e.push(format!("{wg} tcc target only applies to the AppleEvents service"));
                        }
                    }
                }
            }
        }
    }
    for k in ["claude_preseed", "herdr_at_boot"] {
        if m.get(&Key::s(k)).is_some_and(|b| b.as_bool().is_none()) {
            e.push(format!("{wg} {k} must be true or false"));
        }
    }
}

fn vm_one(name: &Key, spec: &Node, e: &mut Vec<String>) {
    let nm = name.py_str();
    if !name.as_str().is_some_and(|s| loop_name_re().is_match(s)) {
        e.push(format!("machine {}: name must be letters, digits, . _ -", name.repr()));
        return;
    }
    let wh = format!("machine {nm}");
    let Some(m) = spec.as_map() else {
        e.push(format!("{wh}: must be a map"));
        return;
    };
    e.extend(unknown(&wh, m, &VM_KEYS));
    let linux = is_linux(m);
    if let Some(o) = m.get(&Key::s("os")) {
        if !o.as_str().is_some_and(|o| OSES.contains(&o)) {
            e.push(format!("{wh}: os must be one of {}, got {}", OSES.join(", "), o.repr()));
        }
    }
    if linux {
        for k in ["ui"] {
            if m.contains_key(&Key::s(k)) {
                e.push(format!("{wh}: {k} is macOS only, it cannot be used with os: linux"));
            }
        }
        // vnc is macOS Screen Sharing; the hypervisor's own VNC shows any guest's framebuffer, Linux included.
        if m.get(&Key::s("display")).and_then(|d| d.as_str()).is_some_and(|d| d == "vnc") {
            e.push(format!("{wh}: display vnc is macOS only (Screen Sharing); use vnc-hypervisor or none with os: linux"));
        }
    }
    if let Some(d) = m.get(&Key::s("driver")) {
        if !d.as_str().is_some_and(|d| VM_DRIVERS.contains(&d)) {
            e.push(format!("{wh}: unknown driver {} (known: {})", d.repr(), VM_DRIVERS.join(", ")));
        }
    }
    match m.get(&Key::s("image")) {
        Some(n) if matches!(&n.kind, NodeKind::Str(s) if !s.trim().is_empty() && !s.chars().any(char::is_whitespace)) => {}
        _ => e.push(format!("{wh}: image must be a non-empty string without spaces")),
    }
    if let Some(c) = m.get(&Key::s("cpu")) {
        if !c.as_i64().is_some_and(|c| (1..=64).contains(&c)) {
            e.push(format!("{wh}: cpu must be an integer from 1 to 64"));
        }
    }
    for k in ["memory", "disk"] {
        if let Some(c) = m.get(&Key::s(k)) {
            if !c.as_str().is_some_and(|s| size_re().is_match(s)) {
                e.push(format!("{wh}: {k} must look like 24G or 8192M"));
            }
        }
    }
    if let Some(d) = m.get(&Key::s("display")) {
        if !d.as_str().is_some_and(|d| DISPLAYS.contains(&d)) {
            e.push(format!("{wh}: display must be vnc, vnc-hypervisor or none"));
        }
    }
    if let Some(p) = m.get(&Key::s("vnc_port")) {
        if !p.as_i64().is_some_and(|p| (1024..=65535).contains(&p)) {
            e.push(format!("{wh}: vnc_port must be a port from 1024 to 65535"));
        }
        if m.get(&Key::s("display")).and_then(|d| d.as_str()) != Some("vnc-hypervisor") {
            e.push(format!("{wh}: vnc_port needs display: vnc-hypervisor"));
        }
    }
    if let Some(n) = m.get(&Key::s("network")) {
        let ok = n.as_str().is_some_and(|n| {
            n == "nat" || n == "softnet" || n.strip_prefix("bridged:").is_some_and(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric() || " -_.".contains(c)))
        });
        if !ok {
            e.push(format!("{wh}: network must be nat, softnet or bridged:<interface> (for example bridged:en0)"));
        }
    }
    if let Some(d) = m.get(&Key::s("dirs")) {
        match d.as_map() {
            None => e.push(format!("{wh}: dirs must be a map of share name to host path")),
            Some(dm) => {
                for (k, v) in dm {
                    if !k.as_str().is_some_and(|s| loop_name_re().is_match(s)) {
                        e.push(format!("{wh}: dirs name {} must be letters, digits, . _ -", k.repr()));
                    }
                    if linux && !k.as_str().is_some_and(|s| secret_name_re().is_match(s) && s != "shared") {
                        e.push(format!("{wh}: dirs name {} on a Linux guest is a path under /mnt: letters, digits, . _ -, starting with a letter or digit, and not shared", k.repr()));
                    }
                    if !matches!(&v.kind, NodeKind::Str(s) if !s.trim().is_empty() && !s.contains(':')) {
                        e.push(format!("{wh}: dirs {} must be a host path (no colons)", k.py_str()));
                    }
                }
            }
        }
    }
    if let Some(p) = m.get(&Key::s("provision")) {
        match p.as_map() {
            None => e.push(format!("{wh}: provision must be a map")),
            Some(pm) => {
                e.extend(unknown(&format!("{wh}: provision"), pm, &PROVISION_KEYS));
                for k in ["brew", "npm", "run", "casks", "apt"] {
                    if let Some(n) = pm.get(&Key::s(k)) {
                        str_list(&wh, &format!("provision {k}"), n, e);
                    }
                }
                if let Some(cs) = pm.get(&Key::s("casks")).and_then(|c| c.as_seq()) {
                    for c in cs {
                        if !c.as_str().is_some_and(|t| cask_re().is_match(t)) {
                            e.push(format!("{wh}: provision cask {} must be a cask name like google-chrome", c.repr()));
                        }
                    }
                }
                if let Some(a) = pm.get(&Key::s("apt")) {
                    if !linux {
                        e.push(format!("{wh}: provision apt needs os: linux"));
                    }
                    for x in a.as_seq().into_iter().flatten() {
                        if !x.as_str().is_some_and(|t| apt_re().is_match(t)) {
                            e.push(format!("{wh}: provision apt package {} must be a Debian package name like jq", x.repr()));
                        }
                    }
                }
                if linux && pm.contains_key(&Key::s("casks")) {
                    e.push(format!("{wh}: provision casks are macOS only, it cannot be used with os: linux"));
                }
                if pm.get(&Key::s("homebrew")).is_some_and(|h| h.as_bool().is_none()) {
                    e.push(format!("{wh}: provision homebrew must be true or false"));
                }
                if let Some(h) = pm.get(&Key::s("herdr")) {
                    if h.as_bool().is_none() {
                        e.push(format!("{wh}: provision herdr must be true or false"));
                    }
                }
            }
        }
    }
    if let Some(s) = m.get(&Key::s("secrets")) {
        secrets_errors(&wh, s, e);
    }
    if let Some(mo) = m.get(&Key::s("moshi")) {
        moshi_errors(&wh, mo, m.get(&Key::s("secrets")), e);
    }
    if let Some(g) = m.get(&Key::s("guest")) {
        guest_errors(&wh, g, m.get(&Key::s("secrets")), linux, e);
    }
    if let Some(u) = m.get(&Key::s("ssh_user")) {
        if !u.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 96 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' || c == '@')) {
            e.push(format!("{wh}: ssh_user must be an account name, or account@host (letters, digits, . _ - and one @)"));
        }
    }
    if let Some(u) = m.get(&Key::s("ui")) {
        let names: Option<Vec<String>> = m
            .get(&Key::s("secrets"))
            .filter(|s| s.is_map())
            .map(|s| s.get("names").and_then(|n| n.as_seq()).map(|s| s.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default());
        e.extend(crate::ui::parse(&wh, u, names.as_deref()).1);
        if m.get(&Key::s("display")).and_then(|d| d.as_str()) != Some("vnc-hypervisor") {
            e.push(format!("{wh}: ui needs display: vnc-hypervisor (the sequences drive the screen over the hypervisor's VNC)"));
        }
    }
    if let Some(a) = m.get(&Key::s("android")) {
        match a.as_map() {
            None => e.push(format!("{wh}: android must be a map")),
            Some(am) => {
                e.extend(unknown(&format!("{wh}: android"), am, &["emulator"]));
                if am.get(&Key::s("emulator")).is_some_and(|x| x.as_str() != Some("host")) {
                    e.push(format!("{wh}: android emulator must be host"));
                }
            }
        }
    }
}

fn is_linux(m: &Map_) -> bool {
    m.get(&Key::s("os")).and_then(|o| o.as_str()) == Some("linux")
}

/// Errors in `machines:` and in each agent's `machine:`; empty when neither is used.
pub fn vm_errors(doc: &Node, agents: &Map_) -> Vec<String> {
    let mut e = Vec::new();
    let mut declared: HashSet<String> = HashSet::new();
    if let Some(ms) = doc.get("machines") {
        match ms.as_map() {
            None if ms.is_null() => {}
            None => e.push("machines must be a map of name to machine".into()),
            Some(mm) => {
                for (n, spec) in mm {
                    vm_one(n, spec, &mut e);
                    declared.insert(n.py_str());
                }
                let mut ports: std::collections::HashMap<i64, String> = std::collections::HashMap::new();
                for (n, spec) in mm {
                    if let Some(p) = spec.get("vnc_port").and_then(|p| p.as_i64()) {
                        if let Some(other) = ports.insert(p, n.py_str()) {
                            e.push(format!("machine {}: vnc_port {p} is already used by machine {other}", n.py_str()));
                        }
                    }
                }
                // Apple's cap is on macOS guests only; Linux guests are not counted
                let macos = mm.values().filter(|s| !s.as_map().is_some_and(is_linux)).count();
                if macos > MAX_MACOS_VMS {
                    e.push(format!(
                        "machines: {macos} macOS machines declared, at most {MAX_MACOS_VMS} are allowed per Mac (Apple license)"
                    ));
                }
            }
        }
    }
    let machine_of = |spec: &Node| -> Option<String> { spec.get("machine").and_then(|n| n.as_str()).map(String::from) };
    for (n, spec) in agents {
        let nm = n.py_str();
        let sm = spec.as_map();
        let mach = sm.and_then(|_| machine_of(spec));
        if let Some(mv) = sm.and_then(|m| m.get(&Key::s("machine"))) {
            match mv.as_str() {
                None => e.push(format!("agent {nm}: machine must be a machine name")),
                Some(t) if !declared.contains(t) => e.push(format!("agent {nm}: machine {t} is not declared under machines")),
                Some(_) => {}
            }
            if let Some(m) = sm {
                if m.get(&Key::s("builtin")).and_then(|b| b.as_bool()) == Some(true) {
                    e.push(format!("agent {nm}: a built-in agent runs on the host, it cannot have a machine"));
                }
            }
        }
        if mach.is_none() && !in_declared_guest() && effective_mode(doc, sm).as_deref() == Some("bypassPermissions") {
            e.push(format!("agent {nm}: permission_mode bypassPermissions is only allowed on agents with a machine (the VM is the sandbox)"));
        }
        // an agent and its manager live in the same herdr: both on one machine, or both on the host
        if let Some(rt) = sm.and_then(|m| m.get(&Key::s("reports_to"))).and_then(|r| r.as_str()) {
            if let Some((_, ps)) = agents.iter().find(|(k, _)| k.as_str() == Some(rt)) {
                let pm = machine_of(ps);
                if pm != mach {
                    let show = |m: &Option<String>| m.as_deref().map_or("the host".to_string(), |m| format!("machine {m}"));
                    e.push(format!("agent {nm}: runs on {} but reports to {rt} on {}", show(&mach), show(&pm)));
                }
            }
        }
    }
    e
}

/// True inside a declared machine: its `guest.claude_preseed` stage writes `~/.herdr-vm/machine`. There the whole
/// guest is the sandbox, so its own manifest may run agents with `bypassPermissions`.
fn in_declared_guest() -> bool {
    std::env::var_os("HOME").is_some_and(|h| std::path::Path::new(&h).join(".herdr-vm/machine").is_file())
}
