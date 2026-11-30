//! `export`: a read-only snapshot of the live herdr layout as manifest-shaped YAML, plus the
//! herdr-lazy plugin list.
use hd_herdr::SessionSnapshot;
use hd_manifest::Manifest;
use serde_json::Value;

fn y(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-~ @+".contains(c))
        && !s.starts_with([' ', '-', '~'])
        && !s.ends_with(' ')
        && !matches!(s.to_ascii_lowercase().as_str(), "yes" | "no" | "true" | "false" | "on" | "off" | "null")
        && s.parse::<f64>().is_err();
    if plain {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Declared agents that are running, with where they live (workspace label = bucket, tab, cwd).
/// Named agents the manifest does not declare are listed in a trailing comment block.
pub fn export(m: &Manifest, snap: &SessionSnapshot) -> String {
    let ws_label = |id: &str| snap.workspaces.iter().find(|w| w.workspace_id == id).map(|w| w.label.clone());
    let tab_label = |id: &str| snap.tabs.iter().find(|t| t.tab_id == id).map(|t| t.label.clone());
    let declared = m.agents();
    let mut out = String::from("# herdr-declare export: read-only snapshot of the live herdr layout\n");
    out.push_str(&format!("# herdr {} (protocol {}), {} workspaces, {} tabs, {} panes\n", snap.version, snap.protocol, snap.workspaces.len(), snap.tabs.len(), snap.panes.len()));
    out.push_str("agents:\n");
    let mut extra = vec![];
    for a in &snap.agents {
        let Some(name) = a.name.as_deref() else { continue };
        let Some(d) = declared.iter().find(|d| d.name == name) else {
            extra.push((name.to_string(), ws_label(&a.workspace_id), a.cwd.clone()));
            continue;
        };
        out.push_str(&format!("  {}:\n", y(name)));
        if let Some(r) = &d.reports_to {
            out.push_str(&format!("    reports_to: {}\n", y(r)));
        }
        if let Some(b) = ws_label(&a.workspace_id) {
            out.push_str(&format!("    bucket: {}\n", y(&b)));
        }
        if let Some(t) = tab_label(&a.tab_id) {
            out.push_str(&format!("    # tab: {t}\n"));
        }
        if let Some(c) = &a.cwd {
            out.push_str(&format!("    # cwd: {}\n", y(c)));
        }
        out.push_str(&format!("    # status: {}\n", a.agent_status));
    }
    for d in declared.iter().filter(|d| !snap.agents.iter().any(|a| a.name.as_deref() == Some(d.name.as_str()))) {
        out.push_str(&format!("  # {}: declared, not running\n", d.name));
    }
    if !extra.is_empty() {
        out.push_str("# named agents in herdr that the manifest does not declare:\n");
        for (n, ws, cwd) in extra {
            out.push_str(&format!("#   {n} (workspace {}, cwd {})\n", ws.unwrap_or_else(|| "?".into()), cwd.unwrap_or_else(|| "?".into())));
        }
    }
    out
}

/// The manifest's `plugins` map as the list herdr-lazy reads: one `owner/repo[@ref]` per line,
/// in manifest order. An entry is a string (the source) or a map with `source` or `repo` and an
/// optional `ref`. The herdr-lazy file format is not documented in this repo yet, so this is
/// the plain line form; Phase 1 swaps in its real format.
pub fn plugin_list(m: &Manifest) -> String {
    let Some(Value::Object(map)) = m.free_map("plugins") else { return String::new() };
    let mut out = String::new();
    for (name, v) in map {
        let (src, r) = match v {
            Value::String(s) => (s.clone(), None),
            Value::Object(o) => (
                o.get("source").or_else(|| o.get("repo")).and_then(Value::as_str).unwrap_or(&name).to_string(),
                o.get("ref").and_then(Value::as_str).map(String::from),
            ),
            _ => (name.clone(), None),
        };
        out.push_str(&src);
        if let Some(r) = r {
            out.push('@');
            out.push_str(&r);
        }
        out.push('\n');
    }
    out
}
