//! hd-manifest: the herdr-declare manifest. Loading matches PyYAML `safe_load`; validation, the
//! internal dict and `load()` are ports of the original config loader.
#![allow(clippy::collapsible_if)] // the checks mirror orchconf.py one to one, nested ifs included
mod machine;
mod manifest;
mod node;
mod pyfmt;
mod raw;
mod schema;
mod typed;
mod ui;
mod vm;
mod yaml;

pub use machine::{
    config_path, expand_tokens, expand_user, load, machine, manifest_path, now_local, repo_root, repo_root_of, discover_root, find_root_from, set_root,
    try_now_local, Config, Machine, MANIFEST_NAME,
};
pub use manifest::{has_new_keys, manifest_to_raw, validate_manifest, DECLARED_DIR};
pub use node::{py_type_name, Key, Mark, Node, NodeKind};
pub use pyfmt::{py_repr, py_str_repr};
pub use raw::validate_raw;
pub use schema::json_schema;
pub use typed::{
    inbox_env, legacy_mail_log, read_manifest, AgentDecl, ApprovalPolicy, VmDecl, VmMoshi, VmProvision, VmSecrets, Job, KeyBinding, Manifest, Mode, PluginDecl, QueueDecl, IntercomDecl, StatusDecl, TierRules, World,
};
pub use vm::{MAX_MACOS_VMS, VM_DRIVERS};
pub use yaml::{load_doc, load_str};

/// The internal dict, as `serde_json::Value` (insertion ordered).
pub type Raw = serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);
