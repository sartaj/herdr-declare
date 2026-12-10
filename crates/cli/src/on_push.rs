//! Handing queue items and status notifications to a configured command. The command runs detached, its text goes
//! in on stdin (never argv) and its output goes to a log under `.herdr-declared/`. Ids already handed off are
//! recorded in `.herdr-declared/queue-on-push.json`, so a restart (or the periodic sweep) never repeats one.
use hd_manifest as hm;
use hd_queue::StubQueue;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{Seek, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn dir() -> PathBuf {
    hm::repo_root().join(hm::DECLARED_DIR)
}

/// Run `cmd` (command and arguments) detached with `input` on stdin. Returns at once; the child outlives this process.
pub fn spawn_detached(cmd: &[String], input: &str, log_name: &str) -> Result<(), String> {
    let Some((prog, args)) = cmd.split_first() else { return Err("empty command".into()) };
    let d = dir();
    std::fs::create_dir_all(&d).map_err(|e| format!("create {}: {e}", d.display()))?;
    // stdin from a file, so a big message can never block this process on a pipe
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
    let tmp = d.join(format!(".stdin-{}-{stamp}", std::process::id()));
    let mut f = OpenOptions::new().read(true).write(true).create_new(true).open(&tmp).map_err(|e| format!("{}: {e}", tmp.display()))?;
    let wrote = f.write_all(input.as_bytes()).and_then(|()| f.rewind());
    let log = OpenOptions::new().create(true).append(true).open(d.join(log_name));
    let res = wrote.map_err(|e| e.to_string()).and_then(|()| {
        let mut c = Command::new(prog);
        c.args(args).current_dir(hm::repo_root()).stdin(Stdio::from(f)).process_group(0);
        match log.and_then(|l| Ok((l.try_clone()?, l))) {
            Ok((a, b)) => c.stdout(Stdio::from(a)).stderr(Stdio::from(b)),
            Err(_) => c.stdout(Stdio::null()).stderr(Stdio::null()),
        };
        c.spawn().map_err(|e| format!("run {prog}: {e}"))
    });
    let _ = std::fs::remove_file(&tmp); // the child holds the open file
    let mut child = res?;
    std::thread::spawn(move || {
        let _ = child.wait(); // reap it when this process lives on (mcp, tick)
    });
    Ok(())
}

fn state_path() -> PathBuf {
    dir().join("queue-on-push.json")
}

fn load(p: &Path) -> BTreeSet<String> {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["handed"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()))
        .unwrap_or_default()
}

fn save(p: &Path, set: &BTreeSet<String>) -> Result<(), String> {
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, json!({"handed": set}).to_string()).and_then(|()| std::fs::rename(&tmp, p)).map_err(|e| e.to_string())
}

/// Hand every item in `items` (id, JSON) that is not yet recorded to the command. One process at a time.
fn hand_off(cmd: &[String], items: &[(String, Value)]) -> Vec<String> {
    let mut log = Vec::new();
    if cmd.is_empty() || items.is_empty() {
        return log;
    }
    let _ = std::fs::create_dir_all(dir());
    let Ok(lock) = OpenOptions::new().create(true).append(true).open(dir().join("queue-on-push.lock")) else { return log };
    if lock.lock().is_err() {
        return log;
    }
    let p = state_path();
    let mut set = load(&p);
    for (id, v) in items {
        if set.contains(id) {
            continue;
        }
        match spawn_detached(cmd, &v.to_string(), "queue-on-push.log") {
            Ok(()) => {
                set.insert(id.clone());
                if let Err(e) = save(&p, &set) {
                    log.push(format!("on_push {id}: handed off but cannot record it: {e}"));
                } else {
                    log.push(format!("on_push {id}: handed off"));
                }
            }
            Err(e) => log.push(format!("on_push {id}: {e}")),
        }
    }
    log
}

/// A just-pushed item (the CLI and the MCP tool both come here through `queue_cmd::push`).
pub fn on_new_item(cmd: &[String], id: &str, item: Value) {
    for l in hand_off(cmd, &[(id.to_string(), item)]).iter().filter(|l| !l.ends_with("handed off")) {
        eprintln!("queue: {l}");
    }
}

/// Hand off every open item not recorded yet (restart safety, and items open when `on_push` was first set).
pub fn sweep(q: &StubQueue, cmd: &[String]) -> Vec<String> {
    let open: Vec<(String, Value)> =
        q.entries().iter().filter(|e| e.answer.is_none()).map(|e| (e.item.id.clone(), crate::queue_cmd::entry_json(e))).collect();
    hand_off(cmd, &open)
}
