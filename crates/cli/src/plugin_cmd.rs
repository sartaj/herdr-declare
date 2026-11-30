//! `up` and `doctor`: build the plugin, link it into herdr, and check the setup (contract 8).
use hd_extras as ex;
use hd_manifest as hm;
use std::path::PathBuf;
use std::process::ExitCode;

/// The plugin repo and the managed manifest's declaration of it (the manifest is optional: `up` works from a
/// fresh clone before any repo is managed).
fn plugin_context() -> (Option<PathBuf>, Option<String>) {
    let manifest = hm::discover_root().and_then(|r| hm::read_manifest(&hm::manifest_path(&r)).ok());
    let decl = manifest.as_ref().and_then(|m| m.plugin());
    let root = hm::discover_root().unwrap_or_default();
    let repo = ex::plugin_repo(decl.as_ref().and_then(|d| d.path.as_deref()), &root);
    (repo, decl.and_then(|d| d.min_herdr_version))
}

/// Minimum herdr version from the plugin repo's own herdr-plugin.toml.
fn toml_min_version(repo: &std::path::Path) -> Option<String> {
    let t = std::fs::read_to_string(repo.join("herdr-plugin.toml")).ok()?;
    let d: toml_edit::DocumentMut = t.parse().ok()?;
    d.get("min_herdr_version").and_then(|v| v.as_str()).map(String::from)
}

pub fn doctor() -> ExitCode {
    let (repo, declared_min) = plugin_context();
    let min = repo.as_deref().and_then(toml_min_version).or(declared_min);
    let home = hm::machine().home;
    let mut bad = 0;
    for c in ex::doctor(repo.as_deref(), min.as_deref(), &home) {
        println!("{} {}: {}", if c.ok { "PASS" } else { "FAIL" }, c.name, c.detail);
        bad += usize::from(!c.ok);
    }
    if bad == 0 { ExitCode::SUCCESS } else { ExitCode::from(1) }
}

/// Build (what `herdr plugin link` skips), then link this repo as the herdr-declare plugin.
pub fn up() -> ExitCode {
    let (repo, _) = plugin_context();
    let Some(repo) = repo else {
        eprintln!("up: no plugin repo found (run from the herdr-declare checkout's binary, or set HERDR_DECLARE_PLUGIN_DIR)");
        return ExitCode::from(1);
    };
    println!("up: building {}", repo.display());
    if let Err(e) = ex::run_build(&repo) {
        eprintln!("up: {e}");
        return ExitCode::from(1);
    }
    let herdr = ex::herdr_bin();
    match ex::link_of(&herdr, ex::PLUGIN_ID) {
        Err(e) => {
            eprintln!("up: {e}");
            return ExitCode::from(1);
        }
        Ok(ex::Link::At(p)) if ex::same_dir(&p, &repo) => println!("up: already linked at {}", p.display()),
        Ok(found) => {
            let relink = matches!(found, ex::Link::At(_));
            if let Err(e) = ex::link(&herdr, ex::PLUGIN_ID, &repo, relink) {
                eprintln!("up: {e}");
                return ExitCode::from(1);
            }
            println!("up: linked {}", repo.display());
        }
    }
    // plugin entry points run with herdr's cwd: remember the managed repo for them
    if let Some(root) = hm::discover_root() {
        let file = crate::root::root_file();
        let wrote = file.parent().map(std::fs::create_dir_all).transpose().and_then(|_| std::fs::write(&file, format!("{}\n", root.display())));
        match wrote {
            Ok(()) => println!("up: managed repo {} recorded in {}", root.display(), file.display()),
            Err(e) => eprintln!("up: cannot record the managed repo in {}: {e}", file.display()),
        }
    }
    ExitCode::SUCCESS
}
