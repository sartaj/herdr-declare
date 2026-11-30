//! Dialog detection: a port of approver.py `parse_options`, `detect`, `digest` (lines 56-69, 178-263).
use crate::util::{head, one_line, sha1_hex};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("hard-coded pattern")
}

pub static SOLID_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*[─━]{8,}\s*$"));
static OPTION_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(?:[❯>➤]\s*)?(\d{1,2})\.\s+(\S.*?)\s*$"));
static ASK_RE: LazyLock<Regex> = LazyLock::new(|| re(r"Enter to select"));
static PERM_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)Do you want to [^\n?]{1,100}\?"));
static PLAN_Q_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)Ready to code\?|Would you like to proceed\?"));
static PLAN_OPT_RE: LazyLock<Regex> = LazyLock::new(|| re(r"(?i)auto-accept|manually approve|keep planning"));
static EXTRA_STOP_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*(Enter to|Esc to)"));
static YES_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^Yes\b"));
static DASH_RE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*[╌┄┈]{5,}\s*$"));
/// prompt_scan.OS_RE
static OS_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)Open System Settings|Screen Recording|would like to (record|control)|Accessibility access|request_access")
});
/// Options the model may never pick, whatever it says.
pub static FORBIDDEN_OPTION_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)don.?t ask again|do not ask again|always allow|allow .* (for|during) this session|auto[- ]?mode|auto[- ]?accept|bypass|accept edits|dangerously|clear context|chat about this|type something")
});
/// A permission dialog whose command/path text matches this is a hard-limit candidate: escalate.
pub static DANGER_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\bgit\s+(push|reset\s+--hard|clean|rm|checkout\s+--|branch\s+-D|rebase)\b|\bgh\s+(pr\s+merge|release|repo\s+delete)|\bfly(ctl)?\s+\w|\brm\s+-|\brm\s|\brmdir\b|\bunlink\b|\bsudo\b|--force|--no-verify|\bcurl\b[^\n|]*\|\s*(ba)?sh|\bsend[-_ ]?(email|text|message)|\bimessage\b|\bosascript\b|\bnotify\.sh\b|\bnpm\s+publish|\bdeploy\b")
});

#[derive(Debug, Clone, PartialEq)]
pub struct Dialog {
    /// `os`, `ask`, `plan`, `permission`
    pub kind: String,
    pub question: String,
    pub options: Vec<(u32, String)>,
    pub region: String,
    pub hash: String,
    pub text: String,
}

impl Dialog {
    /// The dict approver.detect returns, as JSON (`options` as `[n, label]` pairs).
    pub fn to_json(&self) -> Value {
        json!({
            "type": self.kind,
            "question": self.question,
            "options": self.options.iter().map(|(n, l)| json!([n, l])).collect::<Vec<_>>(),
            "region": self.region,
            "hash": self.hash,
            "text": self.text,
        })
    }
}

/// `digest(region)`: sha1 of the whitespace-collapsed region, first 12 hex chars.
pub fn digest(region: &str) -> String {
    let collapsed = collapse_ws(region);
    sha1_hex(&collapsed)[..12].to_string()
}

/// `re.sub(r"\s+", " ", s)` (no strip).
fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
            }
            in_ws = true;
        } else {
            in_ws = false;
            out.push(c);
        }
    }
    out
}

/// The last run of numbered options 1..n (continuation lines are appended to the label).
pub fn parse_options(lines: &[String]) -> (Option<usize>, Vec<(u32, String)>) {
    let mut cand: Vec<(usize, u32, String)> = Vec::new();
    for (i, ln) in lines.iter().enumerate() {
        if let Some(c) = OPTION_RE.captures(ln) {
            if let Ok(n) = c[1].parse::<u32>() {
                cand.push((i, n, c[2].to_string()));
            }
        }
    }
    let mut best: Vec<(usize, u32, String)> = Vec::new();
    for s in 0..cand.len() {
        if cand[s].1 != 1 {
            continue;
        }
        let mut run = vec![cand[s].clone()];
        for c in &cand[s + 1..] {
            let last = run.last().map(|r| r.1).unwrap_or(0);
            if c.1 == last + 1 {
                run.push(c.clone());
            } else if c.1 <= last {
                break;
            }
        }
        if run.len() >= 2 {
            best = run;
        }
    }
    let mut opts = Vec::new();
    for k in 0..best.len() {
        let (i, n, label) = &best[k];
        let end = if k + 1 < best.len() { best[k + 1].0 } else { lines.len() };
        let mut parts = vec![label.clone()];
        for ln in &lines[(i + 1).min(lines.len())..end.max(i + 1).min(lines.len())] {
            if ln.trim().is_empty() || SOLID_RE.is_match(ln) || EXTRA_STOP_RE.is_match(ln) {
                break;
            }
            if !ln.starts_with(' ') {
                break;
            }
            parts.push(ln.trim().to_string());
        }
        opts.push((*n, one_line(&parts.join(" "), 300)));
    }
    (best.first().map(|b| b.0), opts)
}

fn slice_join(lines: &[String], a: usize, b: usize) -> String {
    let b = b.min(lines.len());
    let a = a.min(b);
    lines[a..b].join("\n")
}

/// A Dialog or None. Port of approver.detect.
pub fn detect(lines: &[String]) -> Option<Dialog> {
    if lines.is_empty() {
        return None;
    }
    let text = lines.join("\n");
    for ln in lines {
        if OS_RE.is_match(ln) {
            let from = lines.len().saturating_sub(25);
            let region = lines[from..].iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n");
            return Some(Dialog {
                kind: "os".into(),
                question: head(ln.trim(), 160),
                options: vec![],
                hash: digest(&region),
                text: region.clone(),
                region,
            });
        }
    }
    let (first, opts) = parse_options(lines);
    let first = first?;
    let tail_text = lines[first..].join("\n");
    let near = slice_join(lines, first.saturating_sub(3), first + 1);
    let kind = if ASK_RE.is_match(&tail_text) {
        Some("ask")
    } else if PLAN_Q_RE.is_match(&near)
        || (PLAN_Q_RE.is_match(&text) && opts.iter().any(|(_, l)| PLAN_OPT_RE.is_match(l)))
    {
        Some("plan")
    } else if PERM_RE.is_match(&near) && opts.iter().any(|(_, l)| YES_RE.is_match(l)) {
        Some("permission")
    } else {
        None
    }?;
    let mut start = first;
    while start > 0 && !SOLID_RE.is_match(&lines[start]) {
        start -= 1;
        if first - start > 45 {
            start = first.saturating_sub(15);
            break;
        }
    }
    let region = lines[start..].iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n");
    let mut q = String::new();
    for ln in &lines[start.max(first.saturating_sub(6))..first] {
        if !ln.trim().is_empty() && !SOLID_RE.is_match(ln) {
            q = ln.trim().to_string();
        }
    }
    if kind == "permission" {
        let dash: Vec<usize> = (start..first).filter(|&i| DASH_RE.is_match(&lines[i])).collect();
        let body: Vec<String> = if dash.len() >= 2 {
            lines[dash[0] + 1..dash[1]].iter().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
        } else {
            vec![]
        };
        let title = lines[(start + 1).min(first)..first]
            .iter()
            .find(|l| !l.trim().is_empty() && !SOLID_RE.is_match(l))
            .map(|l| l.trim().to_string())
            .unwrap_or_default();
        if !body.is_empty() {
            let t = title.split(" Tip").next().unwrap_or("");
            q = format!("{}: {}", head(t, 30), one_line(&body.join(" "), 110));
        }
    }
    Some(Dialog {
        kind: kind.into(),
        question: head(&q, 160),
        options: opts,
        hash: digest(&region),
        text: lines.iter().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n"),
        region,
    })
}
