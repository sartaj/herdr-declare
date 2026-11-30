//! `open <world>`: a world is a Claude session you drive by hand (not a declared agent): an
//! optional worktree, linked skills and subagents, then a herdr tab running `claude`.
use anyhow::{anyhow, bail, Result};
use hd_herdr::Client;
use hd_manifest::{expand_tokens, machine, Manifest};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// One command. `<pane>` in an argument is replaced by the pane id the herdr step before it printed.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub argv: Vec<String>,
    /// This step creates the pane (its JSON output carries a `pane_id`).
    pub makes_pane: bool,
}

fn step(argv: &[&str]) -> Step {
    Step { argv: argv.iter().map(|s| s.to_string()).collect(), makes_pane: false }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The exact commands `open` runs, in order. `workspace_id` is the id of an existing workspace
/// labelled with the world's bucket, when there is one.
pub fn world_commands(m: &Manifest, name: &str, worktree: Option<&str>, workspace_id: Option<&str>) -> Result<Vec<Step>> {
    let worlds = m.worlds();
    let w = worlds.iter().find(|w| w.name == name).ok_or_else(|| {
        anyhow!("world {name} is not declared (worlds: {})", worlds.iter().map(|w| w.name.as_str()).collect::<Vec<_>>().join(", "))
    })?;
    let mach = machine();
    let cwd = PathBuf::from(expand_tokens(&w.cwd, &mach));
    let mut steps = vec![];
    let dir = match worktree.or(w.worktree.as_deref()) {
        Some(wt) => {
            let base = cwd.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
            let dir = Path::new(&mach.home).join(".herdr/worktrees").join(base).join(wt);
            if !dir.exists() {
                steps.push(step(&["git", "-C", &s(&cwd), "worktree", "add", "-b", wt, &s(&dir)]));
            }
            dir
        }
        None => cwd.clone(),
    };
    let skills = m.declared_skills();
    if !w.skills.is_empty() {
        steps.push(step(&["mkdir", "-p", &s(&dir.join(".claude/skills"))]));
        for sk in &w.skills {
            let src = skills.get(sk).ok_or_else(|| anyhow!("world {name}: skill {sk} is not declared under skills"))?;
            steps.push(step(&["ln", "-sfn", &s(src), &s(&dir.join(".claude/skills").join(sk))]));
        }
    }
    let subs = m.subagents();
    if !w.subagents.is_empty() {
        steps.push(step(&["mkdir", "-p", &s(&dir.join(".claude/agents"))]));
        for sa in &w.subagents {
            let src = subs.get(sa).ok_or_else(|| anyhow!("world {name}: subagent {sa} is not declared under subagents"))?;
            steps.push(step(&["ln", "-sfn", &s(src), &s(&dir.join(".claude/agents").join(format!("{sa}.md")))]));
        }
    }
    let mut create = match (&w.bucket, workspace_id) {
        (Some(_), Some(id)) => {
            step(&["herdr", "tab", "create", "--workspace", id, "--cwd", &s(&dir), "--label", name, "--focus"])
        }
        (Some(b), None) => step(&["herdr", "workspace", "create", "--label", b, "--cwd", &s(&dir), "--focus"]),
        (None, _) => step(&["herdr", "tab", "create", "--cwd", &s(&dir), "--label", name, "--focus"]),
    };
    create.makes_pane = true;
    steps.push(create);
    steps.push(step(&["herdr", "pane", "run", "<pane>", "claude"]));
    Ok(steps)
}

fn quote(a: &str) -> String {
    if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "/._-=:@<>".contains(c)) {
        a.to_string()
    } else {
        format!("'{}'", a.replace('\'', "'\\''"))
    }
}

fn find_pane(v: &Value) -> Option<String> {
    match v {
        Value::Object(o) => {
            if let Some(Value::String(p)) = o.get("pane_id") {
                return Some(p.clone());
            }
            o.values().find_map(find_pane)
        }
        Value::Array(a) => a.iter().find_map(find_pane),
        _ => None,
    }
}

/// Open a world. `dry` prints the commands and runs nothing (the existing-workspace lookup is
/// a read-only `workspace.list`). Otherwise runs them, printing each.
pub fn open_world(m: &Manifest, name: &str, worktree: Option<&str>, dry: bool) -> Result<()> {
    let bucket = m.worlds().into_iter().find(|w| w.name == name).and_then(|w| w.bucket);
    let ws_id = bucket.and_then(|b| {
        Client::new().workspace_list().ok().and_then(|l| l.into_iter().find(|w| w.label == b).map(|w| w.workspace_id))
    });
    let steps = world_commands(m, name, worktree, ws_id.as_deref())?;
    let mut pane = String::new();
    for st in &steps {
        let argv: Vec<String> = st.argv.iter().map(|a| a.replace("<pane>", if dry || pane.is_empty() { "<pane>" } else { &pane })).collect();
        println!("{}", argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "));
        if dry {
            continue;
        }
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let (rc, out) = if argv[0] == "herdr" {
            hd_herdr::cli_run(&refs[1..])
        } else {
            let o = std::process::Command::new(refs[0]).args(&refs[1..]).output()?;
            (o.status.code().unwrap_or(-1), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
        };
        if rc != 0 {
            bail!("`{}` failed (rc={rc}): {}", refs.join(" "), out.trim());
        }
        if st.makes_pane {
            pane = serde_json::from_str::<Value>(out.trim()).ok().as_ref().and_then(find_pane).ok_or_else(|| anyhow!("no pane_id in herdr output: {}", out.trim()))?;
        }
    }
    Ok(())
}
