//! 6.4 runner.log: `<ts> runner <msg>` and `<ts> job <id> rc=<n> ms=<n>`.
use hd_manifest as hm;
use std::io::Write;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct RunnerLog {
    path: PathBuf,
}

impl RunnerLog {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    fn append(&self, text: &str) {
        let ts = hm::now_local().format("%Y-%m-%d %H:%M:%S");
        if let Some(d) = self.path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path) {
            let one: String = text.replace('\n', " ");
            let _ = f.write_all(format!("{ts} {one}\n").as_bytes());
        }
    }

    pub fn msg(&self, msg: &str) {
        self.append(&format!("runner {msg}"));
    }

    pub fn job(&self, id: &str, rc: i32, ms: u128) {
        self.append(&format!("job {id} rc={rc} ms={ms}"));
    }
}
