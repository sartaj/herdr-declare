//! `status`: one view per managed repo of milestones, who is blocked on what, and what needs the owner. Printed as
//! markdown, as JSON, or written as `status.md` + `index.html`; `status tick` is the periodic entry point.
use clap::Subcommand;
use hd_herdr::{AgentStatus, Client};
use hd_manifest as hm;
use hd_queue::StubQueue;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Subcommand)]
pub enum StatusCmd {
    /// The periodic entry point: write the page if changed, notify newly blocked agents, hand off new queue items
    Tick,
}

#[derive(Serialize)]
struct Milestone {
    id: String,
    name: String,
    status: String,
    target: String,
    owner: String,
    next: String,
    blocked: String,
}

#[derive(Serialize)]
struct AgentRow {
    name: String,
    kind: String,
    status: String,
    blocked: bool,
    /// Why it is blocked (empty when it is not).
    reason: String,
    waiting_on: Vec<String>,
}

#[derive(Serialize)]
struct Daily {
    date: String,
    path: String,
    summary: String,
}

#[derive(Serialize)]
struct Status {
    updated: String,
    bottom_line: String,
    needs_you: Vec<Value>,
    /// None when herdr could not be reached; `agents_unavailable` then says why.
    agents: Option<Vec<AgentRow>>,
    agents_unavailable: Option<String>,
    milestones: Vec<Milestone>,
    daily: Option<Daily>,
}

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("status: {msg}");
    ExitCode::from(1)
}

fn decl() -> Result<hm::StatusDecl, String> {
    let m = hm::read_manifest(&hm::config_path(None)).map_err(|e| e.to_string())?;
    m.status().ok_or_else(|| "the manifest has no status: block (see docs/status.md)".to_string())
}

// ---- gathering -------------------------------------------------------------------------------------------------

fn clean(v: &str) -> String {
    let v = v.trim();
    if matches!(v.to_lowercase().as_str(), "none" | "n/a" | "-" | "no") { String::new() } else { v.to_string() }
}

/// `## M1 Name` sections with `key: value` lines. Unknown keys are ignored, missing ones are blank.
fn parse_milestones(text: &str) -> Vec<Milestone> {
    let mut out: Vec<Milestone> = Vec::new();
    for line in text.lines() {
        if let Some(h) = line.strip_prefix("## ") {
            let h = h.trim();
            let (id, name) = h.split_once(char::is_whitespace).map_or((h, ""), |(a, b)| (a, b.trim()));
            out.push(Milestone {
                id: id.into(),
                name: if name.is_empty() { id.into() } else { name.into() },
                status: String::new(),
                target: String::new(),
                owner: String::new(),
                next: String::new(),
                blocked: String::new(),
            });
        } else if line.starts_with('#') {
            // another heading level ends the milestone
        } else if let (Some(m), Some((k, v))) = (out.last_mut(), line.split_once(':')) {
            let v = v.trim();
            match k.trim().to_lowercase().as_str() {
                "status" => m.status = v.to_lowercase().replace([' ', '_'], "-"),
                "target" => m.target = v.into(),
                "owner" => m.owner = v.into(),
                "next" => m.next = v.into(),
                "blocked" => m.blocked = clean(v),
                _ => {}
            }
        }
    }
    out
}

/// The lines under a `## Blocked` heading of an agent's state file.
fn blocked_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if line.starts_with('#') {
            inside = line.trim_start_matches('#').trim().eq_ignore_ascii_case("blocked");
        } else if inside {
            let l = clean(line.trim().trim_start_matches(['-', '*']).trim());
            if !l.is_empty() {
                out.push(l);
            }
        }
    }
    out
}

fn latest_daily(dir: &Path) -> Option<Daily> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "md"))
        .collect();
    files.sort();
    let path = files.pop()?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let mut lines = text.lines().peekable();
    if lines.peek().is_some_and(|l| l.trim() == "---") {
        lines.next();
        for l in lines.by_ref() {
            if l.trim() == "---" {
                break;
            }
        }
    }
    let mut para: Vec<&str> = Vec::new();
    for l in lines {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') {
            if !para.is_empty() {
                break;
            }
            continue;
        }
        para.push(t);
    }
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let date = if stem.len() >= 10 && stem.as_bytes()[4] == b'-' && stem.as_bytes()[7] == b'-' {
        stem[..10].to_string()
    } else {
        std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map(|t| chrono::DateTime::<chrono::Local>::from(t).format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    };
    Some(Daily { date, path: path.display().to_string(), summary: para.join(" ") })
}

fn gather(d: &hm::StatusDecl) -> Status {
    let q = crate::queue_cmd::store();
    let mut open: Vec<_> = q.entries().into_iter().filter(|e| e.answer.is_none()).collect();
    open.sort_by_key(|e| !e.item.is_high()); // stable: oldest first inside each priority
    let needs_you: Vec<Value> = open.iter().map(crate::queue_cmd::entry_json).collect();

    let milestones = d.milestones.as_ref().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse_milestones(&t)).unwrap_or_default();

    let relay = crate::queue_cmd::decl().agent;
    let row = |name: &str, kind: &str, status: &str, herdr_blocked: bool| -> AgentRow {
        let mut waiting: Vec<String> =
            open.iter().filter(|e| e.item.agent == name).map(|e| format!("{} {}: {}", e.item.id, e.item.kind, e.item.title)).collect();
        let asks = open.iter().any(|e| e.item.agent == name && matches!(e.item.kind.as_str(), "decision" | "question"));
        if let Some((_, p)) = d.state_files.iter().find(|(a, _)| a == name) {
            waiting.extend(std::fs::read_to_string(p).map(|t| blocked_lines(&t)).unwrap_or_default());
        }
        // The queue relay agent sits "blocked" whenever it is showing the owner questions: that is its job, not a block.
        let blocked = (herdr_blocked && relay.as_deref() != Some(name)) || asks;
        let reason = if !blocked {
            String::new()
        } else if let Some(first) = waiting.first() {
            if asks { format!("waiting on you: {first}") } else { first.clone() }
        } else {
            "herdr reports it blocked".into()
        };
        AgentRow { name: name.into(), kind: kind.into(), status: status.into(), blocked, reason, waiting_on: waiting }
    };

    // agents herdr lists, then agents that only appear in the queue (not running, or herdr unreachable)
    let mut rows: Vec<AgentRow> = Vec::new();
    let listed = Client::new().agent_list();
    if let Ok(list) = &listed {
        for a in list {
            let Some(name) = a.name.clone().filter(|n| !n.is_empty()) else { continue };
            if rows.iter().any(|r| r.name == name) {
                continue;
            }
            rows.push(row(&name, a.agent.as_deref().unwrap_or(""), a.agent_status.as_str(), a.agent_status == AgentStatus::Blocked));
        }
    }
    let missing = if listed.is_ok() { "not running" } else { "unknown" };
    let mut qnames: Vec<&str> = open.iter().map(|e| e.item.agent.as_str()).collect();
    qnames.sort();
    qnames.dedup();
    for n in qnames {
        if !rows.iter().any(|r| r.name == n) {
            rows.push(row(n, "", missing, false));
        }
    }
    let (agents, unavailable) = match listed {
        Ok(_) => (Some(rows), None),
        Err(e) => (Some(rows), Some(format!("herdr unavailable ({e}); agent states unknown"))),
    };

    let daily = d.daily_dir.as_deref().and_then(latest_daily);
    let mut st = Status {
        updated: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        bottom_line: String::new(),
        needs_you,
        agents,
        agents_unavailable: unavailable,
        milestones,
        daily,
    };
    st.bottom_line = bottom_line(&st);
    st
}

fn bottom_line(s: &Status) -> String {
    let n = |st: &str| s.milestones.iter().filter(|m| m.status == st).count();
    let (off, risk) = (n("off-track"), n("at-risk"));
    let active = s.milestones.iter().filter(|m| m.status != "done").count();
    let mut parts: Vec<String> = Vec::new();
    if !s.milestones.is_empty() {
        parts.push(if off + risk == 0 {
            format!("{active} milestone{} on track", if active == 1 { "" } else { "s" })
        } else {
            let mut v = Vec::new();
            if off > 0 {
                v.push(format!("{off} off track"));
            }
            if risk > 0 {
                v.push(format!("{risk} at risk"));
            }
            format!("milestones: {}", v.join(", "))
        });
    }
    parts.push(match s.needs_you.len() {
        0 => "nothing waiting on you".into(),
        1 => "1 item waiting on you".into(),
        k => format!("{k} items waiting on you"),
    });
    if s.agents_unavailable.is_none() {
        let b = s.agents.as_ref().map_or(0, |a| a.iter().filter(|a| a.blocked).count());
        parts.push(match b {
            0 => "no agents blocked".into(),
            1 => "1 agent blocked".into(),
            k => format!("{k} agents blocked"),
        });
    } else {
        let b = s.agents.as_ref().map_or(0, |a| a.iter().filter(|a| a.blocked).count());
        if b > 0 {
            parts.push(format!("{b} agent{} waiting on you", if b == 1 { "" } else { "s" }));
        }
    }
    let mut t = parts.join("; ");
    if let Some(c) = t.get(..1) {
        t = c.to_uppercase() + &t[1..];
    }
    t + "."
}

// ---- rendering -------------------------------------------------------------------------------------------------

const UPDATED_MD: &str = "updated ";
const UPDATED_HTML: &str = "<p class=\"upd\">updated ";

/// What an agent waits on, minus the item already named in its block reason.
fn rest_waiting(r: &AgentRow) -> impl Iterator<Item = &String> {
    let skip = usize::from(r.blocked && r.waiting_on.first().is_some_and(|w| r.reason.ends_with(w.as_str())));
    r.waiting_on.iter().skip(skip)
}

fn item_str<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn render_md(s: &Status) -> String {
    let mut o = String::new();
    o += "# Status\n";
    o += &format!("{UPDATED_MD}{}\n\n", s.updated);
    o += &format!("## Bottom line\n{}\n\n", s.bottom_line);
    o += &format!("## Needs you ({})\n", s.needs_you.len());
    if s.needs_you.is_empty() {
        o += "Nothing.\n";
    }
    for i in &s.needs_you {
        let hi = if item_str(i, "priority") == "high" { " [high]" } else { "" };
        o += &format!("- {}{hi} from {}: {}\n", item_str(i, "id"), item_str(i, "agent"), item_str(i, "title"));
        for (n, op) in i["options"].as_array().into_iter().flatten().enumerate() {
            o += &format!("  {}. {}\n", n + 1, op.as_str().unwrap_or(""));
        }
    }
    if !s.needs_you.is_empty() {
        o += "answer: Moshi card or the queue tab\n";
    }
    o += "\n## Who is blocked on what\n";
    if let Some(u) = &s.agents_unavailable {
        o += &format!("{u}\n");
    }
    match &s.agents {
        Some(a) if !a.is_empty() => {
            for r in a {
                let kind = if r.kind.is_empty() { String::new() } else { format!("{}, ", r.kind) };
                o += &format!("- {} ({kind}{}){}\n", r.name, r.status, if r.blocked { ": BLOCKED" } else { "" });
                if r.blocked && !r.reason.is_empty() {
                    o += &format!("  {}\n", r.reason);
                }
                for w in rest_waiting(r) {
                    o += &format!("  waiting on {w}\n");
                }
            }
        }
        _ => {
            if s.agents_unavailable.is_none() {
                o += "No agents.\n";
            }
        }
    }
    o += "\n## Milestones\n";
    if s.milestones.is_empty() {
        o += "None found.\n";
    }
    for m in &s.milestones {
        o += &format!("- {} {}: {}\n", m.id, m.name, if m.status.is_empty() { "?" } else { &m.status });
        let meta: Vec<String> = [("due", &m.target), ("owner", &m.owner)].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {v}")).collect();
        if !meta.is_empty() {
            o += &format!("  {}\n", meta.join(", "));
        }
        if !m.next.is_empty() {
            o += &format!("  next: {}\n", m.next);
        }
        if !m.blocked.is_empty() {
            o += &format!("  blocked: {}\n", m.blocked);
        }
    }
    o += "\n## Latest daily summary\n";
    match &s.daily {
        Some(d) => o += &format!("{} ({})\n{}\n", d.date, d.path, d.summary),
        None => o += "None.\n",
    }
    o
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

const CSS: &str = r#":root{--bg:#fafaf7;--fg:#1d1d1b;--mute:#6b6b66;--card:#fff;--line:#e3e3dc;--ok:#1f7a3d;--okbg:#e2f3e7;--warn:#8a5a00;--warnbg:#fdf0d0;--bad:#a62323;--badbg:#fbe1e1;--done:#4b5563;--donebg:#e8eaee}
@media (prefers-color-scheme:dark){:root{--bg:#141413;--fg:#ecece8;--mute:#9a9a94;--card:#1e1e1c;--line:#33332f;--ok:#7bd89a;--okbg:#17301f;--warn:#f0c24d;--warnbg:#3a2e0e;--bad:#ff9a9a;--badbg:#3d1a1a;--done:#b4bcc8;--donebg:#2a2d33}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.5 system-ui,-apple-system,Segoe UI,sans-serif}
main{max-width:42rem;margin:0 auto;padding:16px}h1{font-size:1.4rem;margin:.2rem 0}h2{font-size:1.05rem;margin:1.6rem 0 .5rem;text-transform:uppercase;letter-spacing:.04em;color:var(--mute)}
.upd{color:var(--mute);margin:0;font-size:.9rem}.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:12px 14px;margin:0 0 10px;overflow-wrap:anywhere}
.bl{font-size:1.15rem;font-weight:600}.id{font-weight:700}.mute{color:var(--mute)}.body{white-space:pre-wrap;margin:.4rem 0}
ol{margin:.3rem 0 .3rem 1.2rem;padding:0}.ans{color:var(--mute);font-size:.9rem;margin:.4rem 0 0}
.pill{display:inline-block;border-radius:999px;padding:1px 10px;font-size:.85rem;font-weight:600;background:var(--donebg);color:var(--done)}
.on-track,.idle,.working{background:var(--okbg);color:var(--ok)}.at-risk{background:var(--warnbg);color:var(--warn)}.off-track,.blocked,.high{background:var(--badbg);color:var(--bad)}
.row{display:flex;flex-wrap:wrap;gap:8px;align-items:center}.row .grow{flex:1}"#;

fn pill(class: &str, text: &str) -> String {
    let c: String = class.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '-' }).collect();
    format!("<span class=\"pill {}\">{}</span>", esc(&c), esc(text))
}

fn render_html(s: &Status) -> String {
    let mut o = String::new();
    o += "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n";
    o += "<meta http-equiv=\"refresh\" content=\"60\">\n<title>Status</title>\n";
    o += &format!("<style>\n{CSS}\n</style>\n</head>\n<body>\n<main>\n<h1>Status</h1>\n{UPDATED_HTML}{}</p>\n", esc(&s.updated));
    o += &format!("<h2>Bottom line</h2>\n<div class=\"card bl\">{}</div>\n", esc(&s.bottom_line));
    o += &format!("<h2>Needs you ({})</h2>\n", s.needs_you.len());
    if s.needs_you.is_empty() {
        o += "<div class=\"card mute\">Nothing waiting on you.</div>\n";
    }
    for i in &s.needs_you {
        o += "<div class=\"card\">\n<div class=\"row\"><span class=\"id\">";
        o += &format!("{}</span><span class=\"mute grow\">from {}</span>", esc(item_str(i, "id")), esc(item_str(i, "agent")));
        if item_str(i, "priority") == "high" {
            o += &pill("high", "high");
        }
        o += &format!("</div>\n<div><strong>{}</strong></div>\n", esc(item_str(i, "title")));
        if !item_str(i, "body").is_empty() {
            o += &format!("<div class=\"body\">{}</div>\n", esc(item_str(i, "body")));
        }
        let opts: Vec<&str> = i["options"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if !opts.is_empty() {
            o += "<ol>\n";
            for op in opts {
                o += &format!("<li>{}</li>\n", esc(op));
            }
            o += "</ol>\n";
        }
        o += "<p class=\"ans\">answer: Moshi card or the queue tab</p>\n</div>\n";
    }
    o += "<h2>Who is blocked on what</h2>\n";
    if let Some(u) = &s.agents_unavailable {
        o += &format!("<div class=\"card mute\">{}</div>\n", esc(u));
    }
    match &s.agents {
        Some(a) if !a.is_empty() => {
            for r in a {
                o += "<div class=\"card\"><div class=\"row\">";
                o += &format!("<span class=\"id\">{}</span>", esc(&r.name));
                if !r.kind.is_empty() {
                    o += &format!("<span class=\"mute\">{}</span>", esc(&r.kind));
                }
                o += &format!("<span class=\"grow\"></span>{}", pill(if r.blocked { "blocked" } else { &r.status }, if r.blocked { "blocked" } else { &r.status }));
                o += "</div>\n";
                if r.blocked && !r.reason.is_empty() {
                    o += &format!("<div>{}</div>\n", esc(&r.reason));
                }
                for w in rest_waiting(r) {
                    o += &format!("<div class=\"mute\">waiting on {}</div>\n", esc(w));
                }
                o += "</div>\n";
            }
        }
        _ => {
            if s.agents_unavailable.is_none() {
                o += "<div class=\"card mute\">No agents.</div>\n";
            }
        }
    }
    o += "<h2>Milestones</h2>\n";
    if s.milestones.is_empty() {
        o += "<div class=\"card mute\">None found.</div>\n";
    }
    for m in &s.milestones {
        o += &format!("<div class=\"card\"><div class=\"row\"><span class=\"id\">{}</span><span class=\"grow\">{}</span>", esc(&m.id), esc(&m.name));
        o += &pill(&m.status, if m.status.is_empty() { "?" } else { &m.status });
        o += "</div>\n";
        let meta: Vec<String> = [("due", &m.target), ("owner", &m.owner)].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {}", esc(v))).collect();
        if !meta.is_empty() {
            o += &format!("<div class=\"mute\">{}</div>\n", meta.join(", "));
        }
        if !m.next.is_empty() {
            o += &format!("<div>next: {}</div>\n", esc(&m.next));
        }
        if !m.blocked.is_empty() {
            o += &format!("<div>blocked: {}</div>\n", esc(&m.blocked));
        }
        o += "</div>\n";
    }
    o += "<h2>Latest daily summary</h2>\n";
    match &s.daily {
        Some(d) => o += &format!("<div class=\"card\"><div class=\"mute\">{} &middot; {}</div><div class=\"body\">{}</div></div>\n", esc(&d.date), esc(&d.path), esc(&d.summary)),
        None => o += "<div class=\"card mute\">None.</div>\n",
    }
    o += "</main>\n</body>\n</html>\n";
    o
}

/// Content with the `updated` line removed, to tell a real change from a new timestamp.
fn without_stamp(t: &str) -> String {
    t.lines().filter(|l| !l.starts_with(UPDATED_MD) && !l.starts_with(UPDATED_HTML)).collect::<Vec<_>>().join("\n")
}

/// Write `text` to `dir/name` through a temp file and a rename, only when it differs. Returns true when written.
fn write_if_changed(dir: &Path, name: &str, text: &str) -> Result<bool, String> {
    let p = dir.join(name);
    if std::fs::read_to_string(&p).is_ok_and(|old| without_stamp(&old) == without_stamp(text)) {
        return Ok(false);
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".{name}.tmp{}", std::process::id()));
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &p)).map_err(|e| format!("write {}: {e}", p.display()))?;
    Ok(true)
}

fn write_page(dir: &Path, s: &Status) -> Result<Vec<&'static str>, String> {
    let mut changed = Vec::new();
    if write_if_changed(dir, "status.md", &render_md(s))? {
        changed.push("status.md");
    }
    if write_if_changed(dir, "index.html", &render_html(s))? {
        changed.push("index.html");
    }
    Ok(changed)
}

// ---- tick ------------------------------------------------------------------------------------------------------

fn tick(d: &hm::StatusDecl) -> ExitCode {
    let s = gather(d);
    if let Some(out) = &d.out {
        match write_page(out, &s) {
            Ok(c) if !c.is_empty() => println!("status: wrote {} to {}", c.join(", "), out.display()),
            Ok(_) => {}
            Err(e) => eprintln!("status: {e}"),
        }
    }
    // blocked transitions. With herdr unreachable only queue-derived blocks are known: those can add to the
    // last-seen set but never clear it, so a herdr flap does not repeat a notification.
    {
        let sp = hm::repo_root().join(hm::DECLARED_DIR).join("status-state.json");
        let last: BTreeSet<String> = std::fs::read_to_string(&sp)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["blocked"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()))
            .unwrap_or_default();
        let blocked_now: BTreeSet<String> = s.agents.iter().flatten().filter(|a| a.blocked).map(|a| a.name.clone()).collect();
        let keep: BTreeSet<String> = if s.agents_unavailable.is_some() { last.union(&blocked_now).cloned().collect() } else { blocked_now };
        for a in s.agents.iter().flatten().filter(|a| a.blocked && !last.contains(&a.name)) {
            if d.notify.is_empty() {
                continue;
            }
            let mut msg = format!("{} blocked: {}.", a.name, a.reason.trim_end_matches('.'));
            if let Some(u) = &d.url {
                msg += &format!(" {u}");
            }
            match crate::on_push::spawn_detached(&d.notify, &msg, "status-notify.log") {
                Ok(()) => println!("status: notified: {msg}"),
                Err(e) => eprintln!("status: notify {}: {e}", a.name),
            }
        }
        if keep != last {
            let tmp = sp.with_extension("json.tmp");
            let _ = std::fs::create_dir_all(sp.parent().unwrap_or(Path::new(".")));
            if let Err(e) = std::fs::write(&tmp, json!({"blocked": keep}).to_string()).and_then(|()| std::fs::rename(&tmp, &sp)) {
                eprintln!("status: cannot record blocked set: {e}");
            }
        }
    }
    // queue on_push sweep
    let qd = crate::queue_cmd::decl();
    for l in crate::on_push::sweep(&StubQueue::at(qd.path), &qd.on_push) {
        println!("{l}");
    }
    ExitCode::SUCCESS
}

pub fn run(sub: Option<StatusCmd>, json: bool, watch: bool, write: Option<Option<PathBuf>>) -> ExitCode {
    let d = match decl() {
        Ok(d) => d,
        Err(e) => return fail(e),
    };
    if matches!(sub, Some(StatusCmd::Tick)) {
        return tick(&d);
    }
    if watch {
        loop {
            print!("\x1b[2J\x1b[H{}", render_md(&gather(&d)));
            let _ = std::io::Write::flush(&mut std::io::stdout());
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }
    let s = gather(&d);
    if let Some(w) = write {
        let Some(dir) = w.or_else(|| d.out.clone()) else { return fail("--write needs a directory, or status.out in the manifest") };
        return match write_page(&dir, &s) {
            Ok(c) if c.is_empty() => {
                println!("unchanged: {}", dir.display());
                ExitCode::SUCCESS
            }
            Ok(c) => {
                println!("wrote {} to {}", c.join(", "), dir.display());
                ExitCode::SUCCESS
            }
            Err(e) => fail(e),
        };
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&s).unwrap_or_default());
    } else {
        print!("{}", render_md(&s));
    }
    ExitCode::SUCCESS
}
