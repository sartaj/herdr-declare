//! Error type for the herdr socket client.

use std::io;

/// Everything that can go wrong talking to herdr. `Api` carries the raw `error.code`; the
/// named variants are the codes callers branch on (mapped by [`HerdrError::from_api`]).
#[derive(Debug, thiserror::Error)]
pub enum HerdrError {
    #[error("cannot connect to herdr socket {path}: {source}")]
    Connect { path: String, source: io::Error },
    #[error("herdr socket io error: {0}")]
    Io(#[from] io::Error),
    #[error("herdr call {method} timed out after {secs:.1}s")]
    Timeout { method: String, secs: f64 },
    #[error("herdr protocol error: {0}")]
    Protocol(String),
    #[error("agent_not_found: {0}")]
    AgentNotFound(String),
    #[error("pane_not_found: {0}")]
    PaneNotFound(String),
    #[error("not_found: {0}")]
    NotFound(String),
    #[error("invalid_params: {0}")]
    InvalidParams(String),
    #[error("agent_blocked: {0}")]
    AgentBlocked(String),
    /// The subscriber fell behind the retained history; the server closes the connection.
    #[error("events_lost: {0}")]
    EventsLost(String),
    #[error("{code}: {message}")]
    Api { code: String, message: String },
}

impl HerdrError {
    /// Map a herdr `{"error":{"code","message"}}` body to a variant.
    pub fn from_api(code: &str, message: &str) -> Self {
        let m = message.to_string();
        match code {
            "agent_not_found" => Self::AgentNotFound(m),
            "pane_not_found" => Self::PaneNotFound(m),
            "not_found" => Self::NotFound(m),
            "invalid_params" => Self::InvalidParams(m),
            "agent_blocked" => Self::AgentBlocked(m),
            "events_lost" => Self::EventsLost(m),
            _ => Self::Api { code: code.to_string(), message: m },
        }
    }

    /// The herdr error code for API errors, `None` for transport-level failures.
    pub fn code(&self) -> Option<&str> {
        Some(match self {
            Self::AgentNotFound(_) => "agent_not_found",
            Self::PaneNotFound(_) => "pane_not_found",
            Self::NotFound(_) => "not_found",
            Self::InvalidParams(_) => "invalid_params",
            Self::AgentBlocked(_) => "agent_blocked",
            Self::EventsLost(_) => "events_lost",
            Self::Api { code, .. } => code,
            _ => return None,
        })
    }

    /// True for "the target does not exist" codes (agent, pane or generic not_found).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Self::AgentNotFound(_) | Self::PaneNotFound(_) | Self::NotFound(_))
    }

    /// True when the failure is the transport (socket missing, refused, timeout, eof), i.e.
    /// herdr itself is unreachable rather than rejecting the request.
    pub fn is_transport(&self) -> bool {
        matches!(self, Self::Connect { .. } | Self::Io(_) | Self::Timeout { .. } | Self::Protocol(_))
    }
}

pub type Result<T> = std::result::Result<T, HerdrError>;
