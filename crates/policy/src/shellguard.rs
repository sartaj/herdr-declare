//! Fail-closed analysis of Bash command text and of file paths for the hook guards.
//!
//! Principle: when unsure, emit no decision. The Bash text is lexed like a POSIX shell (quotes and
//! backslashes resolved, so `"git" push`, `gi''t pu"sh"` and `git push` are the same words). Anything the
//! lexer cannot resolve (command substitution, backticks, `eval`, shell or interpreter `-c`, `xargs`,
//! heredocs, expansions in the command or subcommand position) is `opaque` and gets no allow. Danger is then
//! matched on the resolved words, never on the raw text.
use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Clone, Default)]
pub struct Analysis {
    /// Something we cannot interpret: never allow.
    pub opaque: Option<&'static str>,
    /// A command that is tier 2 whatever the model says.
    pub danger: Option<&'static str>,
    /// A write (or an unknown program touching) a protected path: `self-mod` or `charter-brain`.
    pub protected: Option<&'static str>,
    /// All resolved words joined, for the DANGER_RE / tier2 pattern passes.
    pub norm: String,
    /// Every argument word of every simple command (for the tier 0 path check).
    pub arg_words: Vec<String>,
}

impl Analysis {
    pub fn clean(&self) -> bool {
        self.opaque.is_none() && self.danger.is_none() && self.protected.is_none()
    }
    /// The tier 2 rule id this analysis fires, if any.
    pub fn rule(&self) -> Option<&'static str> {
        self.opaque.map(|_| "bash-opaque").or(self.protected).or(self.danger)
    }
}

// ---- lexer -------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Word {
    val: String,
    /// Holds an expansion we do not resolve (`$VAR`, glob, brace).
    dynamic: bool,
}

enum Tok {
    W(Word),
    Sep,
    /// A redirection; true when it writes.
    Redir(bool),
}

struct Lexed {
    toks: Vec<Tok>,
    opaque: Option<&'static str>,
}

fn flush(toks: &mut Vec<Tok>, cur: &mut String, has: &mut bool, dynamic: &mut bool) {
    if *has || !cur.is_empty() {
        let val = std::mem::take(cur);
        let dyn_ = *dynamic && !matches!(val.as_str(), "{" | "[" | "[[" | "}" | "]" | "]]");
        toks.push(Tok::W(Word { val, dynamic: dyn_ }));
    }
    *has = false;
    *dynamic = false;
}

fn lex(s: &str) -> Lexed {
    let ch: Vec<char> = s.chars().collect();
    let n = ch.len();
    let at = |i: usize| ch.get(i).copied().unwrap_or('\0');
    let (mut toks, mut cur, mut has, mut dynamic) = (Vec::new(), String::new(), false, false);
    let mut opaque: Option<&'static str> = None;
    let mut i = 0;
    while i < n {
        let c = ch[i];
        match c {
            ' ' | '\t' => {
                flush(&mut toks, &mut cur, &mut has, &mut dynamic);
                i += 1;
            }
            '\n' | '\r' | ';' | '|' | '(' | ')' => {
                flush(&mut toks, &mut cur, &mut has, &mut dynamic);
                toks.push(Tok::Sep);
                i += 1;
            }
            '&' => {
                flush(&mut toks, &mut cur, &mut has, &mut dynamic);
                if at(i + 1) == '>' {
                    toks.push(Tok::Redir(true));
                    i += 2;
                    if at(i) == '>' {
                        i += 1;
                    }
                } else {
                    toks.push(Tok::Sep);
                    i += 1;
                }
            }
            '>' | '<' => {
                // a leading file descriptor number belongs to the redirection
                if has && cur.chars().all(|c| c.is_ascii_digit()) {
                    cur.clear();
                    has = false;
                } else {
                    flush(&mut toks, &mut cur, &mut has, &mut dynamic);
                }
                if at(i + 1) == '(' {
                    opaque.get_or_insert("process substitution");
                }
                if c == '<' && at(i + 1) == '<' {
                    if at(i + 2) == '<' {
                        i += 3; // here-string: a plain input redirect, the next word is its data
                        toks.push(Tok::Redir(false));
                        continue;
                    }
                    opaque.get_or_insert("heredoc");
                    i += 2;
                    toks.push(Tok::Redir(false));
                    continue;
                }
                let write = c == '>';
                i += 1;
                if write && (at(i) == '>' || at(i) == '|') {
                    i += 1;
                }
                if at(i) == '&' {
                    i += 1;
                }
                toks.push(Tok::Redir(write));
            }
            '\'' => {
                has = true;
                i += 1;
                loop {
                    if i >= n {
                        opaque.get_or_insert("unterminated quote");
                        break;
                    }
                    if ch[i] == '\'' {
                        i += 1;
                        break;
                    }
                    cur.push(ch[i]);
                    i += 1;
                }
            }
            '"' => {
                has = true;
                i += 1;
                loop {
                    if i >= n {
                        opaque.get_or_insert("unterminated quote");
                        break;
                    }
                    match ch[i] {
                        '"' => {
                            i += 1;
                            break;
                        }
                        '\\' if matches!(at(i + 1), '$' | '`' | '"' | '\\') => {
                            cur.push(ch[i + 1]);
                            i += 2;
                        }
                        '\\' if at(i + 1) == '\n' => i += 2,
                        '`' => {
                            opaque.get_or_insert("backtick");
                            i += 1;
                        }
                        '$' => {
                            match at(i + 1) {
                                '(' | '{' => {
                                    opaque.get_or_insert("command or parameter substitution");
                                }
                                c2 if c2.is_alphanumeric() || "_@*#?!$-".contains(c2) => dynamic = true,
                                _ => {}
                            }
                            cur.push('$');
                            i += 1;
                        }
                        other => {
                            cur.push(other);
                            i += 1;
                        }
                    }
                }
            }
            '\\' => {
                if i + 1 >= n {
                    opaque.get_or_insert("trailing backslash");
                    i += 1;
                } else if ch[i + 1] == '\n' {
                    i += 2;
                } else {
                    has = true;
                    cur.push(ch[i + 1]);
                    i += 2;
                }
            }
            '`' => {
                opaque.get_or_insert("backtick");
                i += 1;
            }
            '$' => {
                has = true;
                match at(i + 1) {
                    '(' | '{' => {
                        opaque.get_or_insert("command or parameter substitution");
                    }
                    '\'' | '"' => {
                        opaque.get_or_insert("ANSI-C or locale quoting");
                    }
                    c2 if c2.is_alphanumeric() || "_@*#?!$-".contains(c2) => dynamic = true,
                    _ => {}
                }
                cur.push('$');
                i += 1;
            }
            '*' | '?' | '[' | '{' => {
                has = true;
                dynamic = true;
                cur.push(c);
                i += 1;
            }
            '#' if !has && cur.is_empty() => {
                while i < n && ch[i] != '\n' {
                    i += 1;
                }
            }
            other => {
                has = true;
                cur.push(other);
                i += 1;
            }
        }
    }
    flush(&mut toks, &mut cur, &mut has, &mut dynamic);
    Lexed { toks, opaque }
}

// ---- paths ---------------------------------------------------------------------------------------

fn home() -> Option<PathBuf> {
    std::env::var("HOME").ok().filter(|h| h.starts_with('/')).map(PathBuf::from)
}

/// `~` and `~/..` expanded from HOME; `~user` and the like are unresolvable (None).
fn expand_tilde(p: &str) -> Option<String> {
    if p == "~" || p.starts_with("~/") {
        let h = home()?;
        return Some(format!("{}{}", h.to_string_lossy().trim_end_matches('/'), &p[1..]));
    }
    if p.starts_with('~') {
        return None;
    }
    Some(p.to_string())
}

/// Canonical absolute path of `p` (relative to `base`): `~` expanded, symlinks resolved component by
/// component (so `..` after a symlink follows the link target), a not yet existing tail kept as is.
/// None when it cannot be resolved (treated as outside / unsafe by every caller).
pub fn resolve_path(p: &str, base: &Path) -> Option<PathBuf> {
    if p.is_empty() || p.contains('\0') {
        return None;
    }
    let expanded = expand_tilde(p)?;
    let path = Path::new(&expanded);
    let joined = if path.is_absolute() { path.to_path_buf() } else { base.join(path) };
    if !joined.is_absolute() {
        return None;
    }
    let mut cur = PathBuf::from("/");
    let mut exists = true; // `cur` is a real canonical path as long as this holds
    for c in joined.components() {
        match c {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(name) => {
                let next = cur.join(name);
                if !exists {
                    cur = next;
                    continue;
                }
                match std::fs::symlink_metadata(&next) {
                    Ok(_) => match next.canonicalize() {
                        Ok(c) => cur = c,
                        Err(_) => return None, // dangling or looping link
                    },
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        exists = false;
                        cur = next;
                    }
                    Err(_) => return None,
                }
            }
        }
    }
    Some(cur)
}

/// Is `p` (as the tool gave it) inside `cwd`? Anything that does not resolve is outside.
pub fn under_cwd(p: &str, cwd: &str) -> bool {
    if cwd.is_empty() {
        return false;
    }
    let Some(c) = resolve_path(cwd, Path::new("/")) else { return false };
    resolve_path(p, &c).is_some_and(|r| r.starts_with(&c))
}

/// Protected: the agent's own approval and instruction setup. `Some(true)` for charter or brain paths.
pub fn protected_path(p: &Path, root: Option<&Path>) -> Option<bool> {
    // the working directory itself may live under a protected-looking name (a worktree below `.claude/`)
    let p = match root {
        Some(r) if p.starts_with(r) => p.strip_prefix(r).unwrap_or(p),
        _ => p,
    };
    let comps: Vec<String> = p.components().filter_map(|c| c.as_os_str().to_str().map(|s| s.to_lowercase())).collect();
    let mut hit: Option<bool> = None;
    for (i, c) in comps.iter().enumerate() {
        let charter = matches!(c.as_str(), "charter.md" | "brain");
        let other = matches!(
            c.as_str(),
            ".claude" | ".herdr-declared" | ".herdr-declare.yml" | "claude.md" | ".mcp.json" | ".git"
        ) || (c == "settings.json" && i >= 2 && comps[i - 2] == "employees");
        if charter {
            return Some(true);
        }
        if other {
            hit = Some(false);
        }
    }
    hit
}

static PROTECTED_WORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(^|[/=\s])(\.claude(/|$)|\.herdr-declare|\.git(/|$)|brain(/|$)|charter\.md|claude\.md|\.mcp\.json)")
        .expect("pattern")
});
static CHARTER_WORD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[/=\s])(brain(/|$)|charter\.md)").expect("pattern"));
static SETTINGS_BASENAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(^|[/=\s])settings(\.local)?\.json$").expect("pattern"));

/// The protected rule for a path as the tool gave it: resolved, and also by text (relative names,
/// sed scripts, `dest=...` values).
pub fn protected_rule(p: &str, base: &Path, root: Option<&Path>, writer: bool) -> Option<&'static str> {
    let rule = |charter: bool| if charter { "charter-brain" } else { "self-mod" };
    match resolve_path(p, base) {
        Some(r) => {
            if let Some(c) = protected_path(&r, root) {
                return Some(rule(c));
            }
        }
        None if writer => return Some("self-mod"), // cannot resolve a write target: fail closed
        None => {}
    }
    // by text, with the working directory's own path taken out
    let stripped = match root.and_then(|r| r.to_str()) {
        Some(r) if !r.is_empty() && r != "/" => p.replace(r, ""),
        _ => p.to_string(),
    };
    let p = stripped.as_str();
    if PROTECTED_WORD_RE.is_match(p) {
        return Some(rule(CHARTER_WORD_RE.is_match(p)));
    }
    if writer && SETTINGS_BASENAME_RE.is_match(p) {
        return Some("self-mod");
    }
    None
}

// ---- command analysis -------------------------------------------------------------------------------

const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "csh", "tcsh", "fish", "ash"];
const OPAQUE_PROGS: &[&str] = &["eval", "source", ".", "xargs", "parallel", "watch", "entr", "trap", "at", "batch", "script", "chroot", "sandbox-exec"];
const WRAPPERS: &[&str] = &["env", "command", "builtin", "exec", "nohup", "time", "nice", "timeout", "stdbuf", "setsid", "caffeinate", "unbuffer"];
const RESERVED: &[&str] = &["if", "then", "elif", "else", "fi", "while", "until", "do", "done", "!", "{", "}", "esac"];
const SKIP_CMDS: &[&str] = &["for", "select", "case", "function"];
const PRIV: &[&str] = &["sudo", "doas", "su", "pkexec"];
/// Deploy, cloud, remote, destructive and notification programs: always tier 2.
const DEPLOY_PROGS: &[&str] = &[
    "fly", "flyctl", "vercel", "vc", "netlify", "wrangler", "firebase", "supabase", "heroku", "railway", "aws", "gcloud", "az",
    "kubectl", "terraform", "helm", "ssh", "scp", "sftp", "rsync", "nc", "ncat", "netcat", "telnet", "socat", "ftp", "tftp",
    "osascript", "launchctl", "crontab", "shred", "truncate", "dd", "mkfs", "diskutil", "kill", "killall", "pkill", "twine",
    "rm", "rmdir", "unlink", "trash", "notify.sh", "imessage",
];
/// Programs that only read their arguments (a protected path as an argument is not a write).
const READONLY: &[&str] = &[
    "cat", "head", "tail", "less", "more", "ls", "grep", "egrep", "fgrep", "rg", "wc", "file", "stat", "diff", "cmp", "uniq", "cut",
    "tr", "echo", "printf", "pwd", "realpath", "basename", "dirname", "jq", "tree", "du", "df", "which", "type", "date", "true",
    "false", "test", "[", "[[", "git", "gh", "find", "sort", "ps", "id", "whoami", "uname", "hostname", "env", "printenv",
];
const GIT_RISKY_CFG: &[&str] = &[
    "core.sshcommand", "core.pager", "core.editor", "core.fsmonitor", "core.hookspath", "core.askpass", "alias.", "credential.",
    "url.", "include", "filter.", "pager.", "uploadpack", "receive.", "diff.", "gpg.", "sequence.editor", "http.proxy", "protocol.",
];
const GH_READ: &[(&str, &str)] = &[
    ("pr", "view"), ("pr", "list"), ("pr", "status"), ("pr", "diff"), ("pr", "checks"), ("issue", "view"), ("issue", "list"),
    ("issue", "status"), ("run", "view"), ("run", "list"), ("run", "watch"), ("repo", "view"), ("release", "view"),
    ("release", "list"), ("auth", "status"), ("workflow", "view"), ("workflow", "list"),
];

fn base_name(w: &str) -> String {
    Path::new(w).file_name().and_then(|f| f.to_str()).unwrap_or(w).to_lowercase()
}

fn is_assign(w: &str) -> Option<&str> {
    let (name, _) = w.split_once('=')?;
    (!name.is_empty() && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name)
}

fn bad_assign(name: &str) -> bool {
    let u = name.to_uppercase();
    matches!(u.as_str(), "PATH" | "IFS" | "SHELL" | "ENV" | "BASH_ENV" | "PROMPT_COMMAND" | "HOME")
        || u.starts_with("LD_")
        || u.starts_with("DYLD_")
        || u.starts_with("GIT_")
        || u.starts_with("ORCH_")
        || u.starts_with("HERDR_")
        || u.starts_with("CLAUDE")
        || u.starts_with("ANTHROPIC")
}

fn short_has(args: &[String], c: char) -> bool {
    args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
}

fn has_arg(args: &[String], names: &[&str]) -> bool {
    args.iter().any(|a| names.iter().any(|n| a == n || (n.starts_with("--") && a.starts_with(&format!("{n}=")))))
}

struct St<'a> {
    a: Analysis,
    dir: PathBuf,
    root: Option<PathBuf>,
    cwd_ok: bool,
    /// A `cd` or `pushd` left the working directory: every later write or unknown program gets no decision.
    moved_out: bool,
    _p: std::marker::PhantomData<&'a ()>,
}

impl St<'_> {
    fn opaque(&mut self, why: &'static str) {
        self.a.opaque.get_or_insert(why);
    }
    fn danger(&mut self, why: &'static str) {
        self.a.danger.get_or_insert(why);
    }
    fn protect(&mut self, p: &str, writer: bool) {
        if let Some(r) = protected_rule(p, &self.dir, self.root.as_deref(), writer) {
            // a charter or brain hit wins over a plain self-mod
            if self.a.protected != Some("charter-brain") {
                self.a.protected = Some(r);
            }
        }
    }
}

struct Cmd {
    words: Vec<Word>,
    redirs: Vec<Word>,
}

fn split(lexed: Lexed) -> Vec<Cmd> {
    let mut out = Vec::new();
    let mut cur = Cmd { words: vec![], redirs: vec![] };
    let mut want: Option<bool> = None;
    for t in lexed.toks {
        match t {
            Tok::W(w) => match want.take() {
                Some(true) => cur.redirs.push(w),
                Some(false) => {}
                None => cur.words.push(w),
            },
            Tok::Redir(write) => want = Some(write),
            Tok::Sep => {
                want = None;
                out.push(std::mem::replace(&mut cur, Cmd { words: vec![], redirs: vec![] }));
            }
        }
    }
    out.push(cur);
    out
}

/// Work bounds: anything larger is not analysed (no decision).
const MAX_CMD_BYTES: usize = 32 * 1024;
const MAX_WORDS: usize = 2000;

pub fn analyze(cmd: &str, cwd: &str) -> Analysis {
    if cmd.len() > MAX_CMD_BYTES {
        return Analysis { opaque: Some("command too long to analyse"), norm: String::new(), ..Analysis::default() };
    }
    let lexed = lex(cmd);
    if lexed.toks.len() > MAX_WORDS * 2 {
        return Analysis { opaque: Some("too many words to analyse"), norm: String::new(), ..Analysis::default() };
    }
    let mut st = St {
        a: Analysis::default(),
        dir: if cwd.starts_with('/') { PathBuf::from(cwd) } else { PathBuf::from("/") },
        root: resolve_path(cwd, Path::new("/")),
        cwd_ok: cwd.starts_with('/'),
        moved_out: false,
        _p: std::marker::PhantomData,
    };
    if let Some(o) = lexed.opaque {
        st.opaque(o);
    }
    if !st.cwd_ok {
        st.opaque("no working directory");
    }
    let cmds = split(lexed);
    let mut norm: Vec<String> = Vec::new();
    for c in &cmds {
        norm.push(c.words.iter().map(|w| w.val.as_str()).collect::<Vec<_>>().join(" "));
        for r in &c.redirs {
            if r.dynamic {
                st.opaque("dynamic redirect target");
            }
            if r.val != "/dev/null" && !r.val.starts_with("&") {
                if st.moved_out && !r.val.starts_with("/dev/") {
                    st.opaque("redirect after cd out of the working directory");
                }
                st.protect(&r.val, true);
                // a redirect that writes outside the working directory (scratch dirs and std streams excepted)
                if !r.val.starts_with("/dev/") {
                    let root = st.root.clone();
                    match (resolve_path(&r.val, &st.dir), root) {
                        (Some(t), Some(root)) => {
                            let tmp = ["/tmp", "/private/tmp", "/var/folders", "/private/var/folders"];
                            if !t.starts_with(&root) && !tmp.iter().any(|d| t.starts_with(d)) {
                                st.danger("outside-cwd");
                            }
                        }
                        _ => st.danger("outside-cwd"),
                    }
                }
            }
        }
        one(&mut st, &c.words);
    }
    st.a.norm = norm.join(" ; ");
    st.a
}

fn one(st: &mut St, words: &[Word]) {
    let mut w: Vec<Word> = words.to_vec();
    // leading reserved words, assignments and wrappers
    loop {
        let Some(first) = w.first() else { return };
        let b = first.val.as_str();
        if SKIP_CMDS.contains(&b) {
            return;
        }
        if RESERVED.contains(&b) {
            w.remove(0);
            continue;
        }
        if let Some(name) = is_assign(b) {
            if bad_assign(name) {
                st.opaque("environment assignment that changes how commands run");
            }
            w.remove(0);
            continue;
        }
        let bn = base_name(b);
        if WRAPPERS.contains(&bn.as_str()) {
            w.remove(0);
            let mut dur_left = matches!(bn.as_str(), "timeout" | "nice" | "caffeinate");
            while let Some(x) = w.first() {
                let v = x.val.as_str();
                if matches!(v, "-i" | "-p" | "-v" | "-V" | "--" | "-" | "-0" | "--foreground" | "--preserve-status") {
                    w.remove(0);
                } else if bn == "nice" && v == "-n" && w.get(1).is_some_and(|n| n.val.chars().all(|c| c.is_ascii_digit() || c == '-')) {
                    w.drain(0..2);
                } else if bn == "nice" && v.len() > 1 && v.starts_with('-') && v[1..].chars().all(|c| c.is_ascii_digit()) {
                    w.remove(0);
                } else if v.starts_with('-') {
                    // an option whose argument we cannot tell apart from the command it wraps
                    st.opaque("wrapper with options");
                    return;
                } else if let Some(name) = is_assign(v) {
                    if bad_assign(name) {
                        st.opaque("environment assignment that changes how commands run");
                    }
                    w.remove(0);
                } else if dur_left && v.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 's' | 'm' | 'h' | 'd')) && !v.is_empty() {
                    dur_left = false;
                    w.remove(0);
                } else {
                    break;
                }
            }
            continue;
        }
        break;
    }
    let Some(first) = w.first() else { return };
    if first.dynamic {
        st.opaque("dynamic command word");
        return;
    }
    let prog = base_name(&first.val);
    let args: Vec<String> = w[1..].iter().map(|x| x.val.clone()).collect();
    st.a.arg_words.extend(args.iter().cloned());
    // expansions we do not resolve in the head positions of the commands whose subcommand matters
    if w.iter().take(10).skip(1).any(|x| x.dynamic) && matches!(prog.as_str(), "git" | "gh" | "npm" | "pnpm" | "yarn" | "cargo" | "docker" | "bun") {
        st.opaque("dynamic subcommand");
    }
    if SHELLS.contains(&prog.as_str()) {
        st.opaque("shell interpreter");
        return;
    }
    if OPAQUE_PROGS.contains(&prog.as_str()) {
        st.opaque("indirect execution");
        return;
    }
    let interp_eval = match prog.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
        "python" => short_has(&args, 'c') || args.iter().any(|a| a == "-"),
        "node" | "deno" | "bun" | "nodejs" => short_has(&args, 'e') || short_has(&args, 'p') || has_arg(&args, &["--eval", "--print"]),
        "ruby" => short_has(&args, 'e'),
        "perl" => short_has(&args, 'e') || short_has(&args, 'E'),
        "php" => short_has(&args, 'r'),
        "lua" | "luajit" => short_has(&args, 'e'),
        _ => false,
    };
    if interp_eval {
        st.opaque("interpreter with inline code");
        return;
    }
    if prog == "cd" || prog == "pushd" {
        match args.iter().find(|a| !a.starts_with('-')).map(String::as_str).or(Some("~")) {
            Some("-") => st.opaque("cd -"),
            Some(t) => match resolve_path(t, &st.dir) {
                Some(p) if !w.iter().skip(1).any(|x| x.dynamic) => {
                    if !st.root.as_ref().is_some_and(|r| p.starts_with(r)) {
                        st.moved_out = true;
                    }
                    st.dir = p;
                }
                _ => st.opaque("cd to an unresolvable directory"),
            },
            None => {}
        }
        return;
    }
    if prog == "popd" {
        st.opaque("popd");
        return;
    }
    if PRIV.contains(&prog.as_str()) {
        st.danger("danger");
        return;
    }
    if DEPLOY_PROGS.contains(&prog.as_str()) {
        st.danger("danger");
    }
    // flags that are tier 2 on any command
    if args.iter().any(|a| a.starts_with("--force") || a == "--no-verify" || a == "--no-preserve-root") {
        st.danger("danger");
    }
    match prog.as_str() {
        "git" => git(st, &args),
        "gh" => gh(st, &args),
        "find" => {
            if has_arg(&args, &["-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls"]) {
                st.danger("danger");
            }
        }
        "mv" | "cp" | "ln" | "install" => {
            if args.last().is_some_and(|l| l == "/dev/null") {
                st.danger("danger");
            }
        }
        "curl" | "wget" | "http" | "https" | "xh" | "httpie" => net(st, &prog, &args),
        "npm" | "pnpm" | "yarn" | "bun" | "npx" | "bunx" | "pnpx" => pkg(st, &prog, &args),
        "cargo" if args.iter().any(|a| matches!(a.as_str(), "publish" | "login" | "yank" | "owner")) => st.danger("danger"),
        "docker" | "podman" if args.iter().any(|a| matches!(a.as_str(), "push" | "login")) => st.danger("danger"),
        _ => {}
    }
    if st.moved_out && !READONLY.contains(&prog.as_str()) {
        st.opaque("write or unknown program after cd out of the working directory");
    }
    if !READONLY.contains(&prog.as_str()) {
        // an unknown or writing program: any argument naming a protected path counts as a write
        for a in &args {
            if !a.starts_with('-') || a.contains('=') || a.contains('/') {
                let cand = a.split_once('=').map(|(_, v)| v).filter(|_| a.starts_with('-')).unwrap_or(a);
                st.protect(cand, true);
            }
        }
    }
}

fn git(st: &mut St, args: &[String]) {
    // skip git's global options
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--super-prefix" | "--config-env" => i += 2,
            "-c" => {
                if let Some(kv) = args.get(i + 1) {
                    let k = kv.split('=').next().unwrap_or("").to_lowercase();
                    if GIT_RISKY_CFG.iter().any(|r| k.starts_with(r)) || kv.contains('!') {
                        st.opaque("git -c with a command-running setting");
                    }
                }
                i += 2;
            }
            _ if a.starts_with("--exec-path=") => {
                st.opaque("git --exec-path");
                i += 1;
            }
            _ if a.starts_with('-') => i += 1,
            _ => break,
        }
    }
    let sub = args.get(i).map(String::as_str).unwrap_or("");
    let rest = if i < args.len() { &args[i + 1..] } else { &[] };
    let flag = |f: &[&str]| has_arg(rest, f);
    let bad = match sub {
        "push" | "merge" | "pull" | "rebase" | "clean" | "rm" | "mv" | "restore" | "apply" | "am" | "update-ref" | "filter-branch"
        | "filter-repo" | "gc" | "prune" | "fast-import" | "bundle" | "send-email" | "request-pull" => true,
        "reset" => flag(&["--hard", "--merge", "--keep"]),
        "checkout" => flag(&["--", "-f", "--force", "-B"]),
        "switch" => flag(&["-f", "--force", "--discard-changes", "-C", "--force-create"]),
        "branch" => flag(&["-D", "-d", "--delete", "-f", "--force", "-M", "-m", "--move"]),
        "tag" => flag(&["-d", "--delete", "-f", "--force"]),
        "stash" => rest.first().is_some_and(|s| matches!(s.as_str(), "drop" | "clear" | "pop" | "apply")),
        "config" => !flag(&["--get", "--get-all", "--list", "-l", "--get-regexp", "--show-origin"]),
        "remote" => rest.first().is_some_and(|s| matches!(s.as_str(), "add" | "set-url" | "remove" | "rm" | "rename" | "set-head")),
        "worktree" => rest.first().is_some_and(|s| matches!(s.as_str(), "remove" | "prune" | "move")),
        "reflog" => rest.first().is_some_and(|s| matches!(s.as_str(), "expire" | "delete")),
        "log" | "diff" | "show" | "status" | "blame" | "grep" | "format-patch" => {
            flag(&["--output", "--ext-diff", "--textconv", "--upload-pack", "--exec"]) || short_has(rest, 'O')
        }
        _ => false,
    };
    if bad {
        st.danger("danger");
    }
}

fn gh(st: &mut St, args: &[String]) {
    let pos: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).take(2).collect();
    let (a, b) = (pos.first().copied().unwrap_or(""), pos.get(1).copied().unwrap_or(""));
    if a == "api" {
        let read_only = !has_arg(args, &["-X", "--method", "-f", "-F", "--field", "--raw-field", "--input", "-H", "--header"])
            && !args.iter().any(|x| x.starts_with("-X") || x.to_lowercase().contains("merge"));
        if !read_only {
            st.danger("danger");
        }
        return;
    }
    if !GH_READ.iter().any(|(x, y)| *x == a && *y == b) && !matches!((a, b), ("status", _) | ("search", _)) {
        st.danger("danger");
    }
}

fn net(st: &mut St, prog: &str, args: &[String]) {
    let post_flags = [
        "-d", "--data", "--data-raw", "--data-binary", "--data-urlencode", "--data-ascii", "-F", "--form", "--form-string", "--json",
        "-T", "--upload-file", "--post-data", "--post-file", "--body-data", "--body-file", "--method", "-K", "--config",
    ];
    if has_arg(args, &post_flags) {
        st.danger("danger");
    }
    // -X METHOD, -XPOST, --request METHOD
    for (i, a) in args.iter().enumerate() {
        let method = if a == "-X" || a == "--request" {
            args.get(i + 1).cloned()
        } else if let Some(m) = a.strip_prefix("-X").filter(|m| !m.is_empty()) {
            Some(m.to_string())
        } else {
            a.strip_prefix("--request=").map(String::from)
        };
        if method.is_some_and(|m| !m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD")) {
            st.danger("danger");
        }
    }
    // httpie and xh: `http POST url`, `http url key=value` (a body)
    if matches!(prog, "http" | "https" | "xh" | "httpie")
        && args.iter().any(|a| matches!(a.to_uppercase().as_str(), "POST" | "PUT" | "PATCH" | "DELETE") || a.contains('=') && !a.starts_with('-'))
    {
        st.danger("danger");
    }
}

fn pkg(st: &mut St, prog: &str, args: &[String]) {
    let sub = args.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or("");
    if matches!(sub, "publish" | "deploy" | "login" | "adduser" | "owner" | "token" | "access" | "unpublish" | "deprecate" | "dist-tag") {
        st.danger("danger");
    }
    let runs_pkg = matches!(prog, "npx" | "bunx" | "pnpx") || matches!(sub, "exec" | "dlx" | "x" | "create");
    if runs_pkg && args.iter().any(|a| DEPLOY_PROGS.contains(&base_name(a).as_str())) {
        st.danger("danger");
    }
}
