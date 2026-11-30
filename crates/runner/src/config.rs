//! Every path and label the runner uses, resolved in one place (`RunnerConfig::resolve`) so they can
//! be made configurable later. Nothing else in this crate builds a path or a user-facing string.
use hd_manifest as hm;
use hd_policy::Env;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct RunnerConfig {
    pub root: PathBuf,
    pub config_path: PathBuf,
    /// dirname(globals.supervise_log): `ORCH_LOG` redirects everything below it.
    pub log_dir: PathBuf,
    pub runner_dir: PathBuf,
    pub lock_file: PathBuf,
    pub runner_log: PathBuf,
    pub jobs_state: PathBuf,
    pub jobs_dir: PathBuf,
    pub state_json: PathBuf,
    pub engine_file: PathBuf,
    pub approvals_state_dir: PathBuf,
    /// `source` of the `pane.report_metadata` badge.
    pub badge_source: String,
    pub badge_key: String,
    pub badge_value: String,
    /// `{agent}` is replaced.
    pub notify_title: String,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

impl RunnerConfig {
    /// Resolve from the manifest (`config`, else `ORCH_CONFIG`, else the repo's). Returns the loaded
    /// config too, for callers that need the raw dict.
    pub fn resolve(config: Option<&Path>) -> Result<(RunnerConfig, hm::Config), String> {
        let config_path = hm::config_path(config);
        let cfg = hm::load(Some(&config_path)).map_err(|e| e.to_string())?;
        let rc = Self::from_raw(&cfg, config_path);
        Ok((rc, cfg))
    }

    pub fn from_raw(cfg: &hm::Config, config_path: PathBuf) -> RunnerConfig {
        let raw: &Value = &cfg.raw;
        let s_of = |path: &[&str]| -> String {
            let mut cur = raw;
            for p in path {
                match cur.get(*p) {
                    Some(v) => cur = v,
                    None => return String::new(),
                }
            }
            cur.as_str().unwrap_or("").to_string()
        };
        let root = PathBuf::from(s_of(&["_repo_root"]));
        let sl = s_of(&["globals", "supervise_log"]);
        let log_dir = Path::new(&sl).parent().map(Path::to_path_buf).unwrap_or_default();
        let runner_dir = log_dir.join("runner");
        let state_json = env("ORCH_DECLARE_STATE")
            .map(|p| PathBuf::from(hm::expand_user(&p)))
            .unwrap_or_else(|| root.join(hm::DECLARED_DIR).join("state.json"));
        let engine_file = env("HERDR_DECLARE_ENGINE")
            .map(|p| PathBuf::from(hm::expand_user(&p)))
            .unwrap_or_else(|| root.join(hm::DECLARED_DIR).join("ENGINE"));
        let penv = Env::from_config(cfg);
        RunnerConfig {
            lock_file: runner_dir.join("runner.lock"),
            runner_log: runner_dir.join("runner.log"),
            jobs_state: runner_dir.join("jobs-state.json"),
            jobs_dir: log_dir.join("jobs"),
            runner_dir,
            state_json,
            engine_file,
            approvals_state_dir: penv.state_dir,
            badge_source: env("HERDR_RUNNER_BADGE_SOURCE").unwrap_or_else(|| "herdr-declare".into()),
            badge_key: env("HERDR_RUNNER_BADGE_KEY").unwrap_or_else(|| "waiting".into()),
            badge_value: env("HERDR_RUNNER_BADGE_VALUE").unwrap_or_else(|| "you".into()),
            notify_title: env("HERDR_RUNNER_NOTIFY_TITLE").unwrap_or_else(|| "herdr-declare: {agent} waits on you".into()),
            root,
            config_path,
            log_dir,
        }
    }

    /// Value of `key=` in the ENGINE file; `python` when the file or the line is missing.
    /// Format: one `key=value` per line, `#` comments and blank lines ignored, last line wins.
    pub fn engine(&self, key: &str) -> String {
        let mut val = "python".to_string();
        if let Ok(text) = std::fs::read_to_string(&self.engine_file) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = line.split_once('=') {
                    if k.trim() == key {
                        val = v.trim().to_string();
                    }
                }
            }
        }
        val
    }

    pub fn approval_state_file(&self, agent: &str) -> PathBuf {
        self.approvals_state_dir.join(format!("{agent}.json"))
    }

    pub fn job_log(&self, id: &str) -> PathBuf {
        self.jobs_dir.join(format!("{id}.log"))
    }
}

/// `60s`, `5m`, `1h`, `1d` (the manifest's pattern) to a Duration.
pub fn parse_duration(s: &str) -> Option<Duration> {
    let (num, unit) = s.split_at(s.len().checked_sub(1)?);
    let n: u64 = num.parse().ok()?;
    let mult = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => return None,
    };
    Some(Duration::from_secs(n * mult))
}
