//! hd-plan: `plan` and `apply` (port of the original declare script) and the keep-alive supervisor
//! (port of the original supervisor script). Strings and ordering are copied from the Python, line by line.
#![allow(clippy::collapsible_if)] // mirrors the Python control flow one to one
mod declare;
mod state;
mod supervisor;
mod util;

pub use declare::{Declare, GATE};
pub use state::{load_state, lock_apply, new_state, save_state, State, StateError};
pub use supervisor::{OutMode, Supervisor, DISABLED_PAUSE_PROMPT};
pub use util::{outln, run_proc, ProcRunner, Runner};
