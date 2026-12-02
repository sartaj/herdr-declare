//! hd-machine: declared VMs. A `Driver` runs them (today `Tart`, which shells out to `tart`), `secrets` puts a
//! machine's gopass sub-store into the guest, `provision` runs the once-per-VM setup steps.
use std::path::{Path, PathBuf};
use std::time::Duration;

pub mod guest;
pub mod moshi;
pub mod proc;
pub mod qr;
pub mod provision;
pub mod secrets;
pub mod ocr;
pub mod tart;
pub mod vnc_info;
pub mod ui;
pub mod vnc;
pub mod vnc_endpoint;

pub use proc::Out;
pub use tart::Tart;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Msg(String),
    #[error("cannot start {0}: {1}")]
    Spawn(String, String),
    #[error("timed out: {0}")]
    Timeout(String),
    #[error("{what} failed (rc {code}): {detail}")]
    Cmd { what: String, code: i32, detail: String },
}

impl Error {
    pub fn msg(s: impl Into<String>) -> Self {
        Error::Msg(s.into())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// What the driver reports about one VM.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VmInfo {
    pub name: String,
    pub running: bool,
    pub source: String,
}

/// The hardware of a VM as it is now.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct VmConfig {
    pub cpu: Option<u32>,
    pub memory_mb: Option<u64>,
    pub disk_gb: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct Resources {
    pub cpu: Option<u32>,
    pub memory_mb: Option<u64>,
    pub disk_gb: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct RunOpts {
    /// (share name, absolute host path)
    pub dirs: Vec<(String, PathBuf)>,
    /// Show a VNC server instead of staying fully headless.
    pub vnc: bool,
    /// Serve the display from the hypervisor (`tart run --vnc-experimental`): no guest permissions, works before
    /// login. The URL and password are kept in a 0600 file for the ui runner, never printed.
    pub vnc_hypervisor: bool,
    /// `nat`, `softnet` or `bridged:<interface>`.
    pub network: String,
}

pub trait Driver {
    fn name(&self) -> &'static str;
    fn list(&self) -> Result<Vec<VmInfo>>;
    fn config(&self, vm: &str) -> Result<VmConfig>;
    /// New VM `vm` from `image` (a local VM name or an OCI image).
    fn clone_vm(&self, image: &str, vm: &str) -> Result<()>;
    fn set(&self, vm: &str, r: &Resources) -> Result<()>;
    /// Boot detached: the VM outlives this process.
    fn run_detached(&self, vm: &str, o: &RunOpts) -> Result<()>;
    fn stop(&self, vm: &str) -> Result<()>;
    fn delete(&self, vm: &str) -> Result<()>;
    fn ip(&self, vm: &str) -> Result<String>;
    /// Run `argv` in the guest (no shell), stdin optional, output captured.
    fn exec(&self, vm: &str, argv: &[String], stdin: Option<&[u8]>, timeout: Duration) -> Result<Out>;
    /// Run `argv` in the guest with our own stdio; the guest's exit code.
    fn exec_inherit(&self, vm: &str, argv: &[String]) -> Result<i32>;
    fn copy_in(&self, vm: &str, host: &Path, guest: &str) -> Result<()>;
    fn copy_out(&self, vm: &str, guest: &str, host: &Path) -> Result<()>;
    /// PNG bytes of the guest screen.
    fn screenshot(&self, vm: &str) -> Result<Vec<u8>>;
    /// Wait until the guest agent answers.
    fn wait_ready(&self, vm: &str, timeout: Duration) -> Result<()>;
}

/// `<home>/...` with a leading `~/` expanded.
pub fn expand_home(p: &str) -> PathBuf {
    if p == "~" || p.starts_with("~/") {
        let home = std::env::var("HOME").unwrap_or_default();
        return PathBuf::from(format!("{}{}", home.trim_end_matches('/'), &p[1..]));
    }
    PathBuf::from(p)
}
