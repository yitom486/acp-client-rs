//! Scoped, single-session stdio client for trusted local executables.
//! The SDK owns the child and its pipes. Nothing is started at import time.

mod connection;
pub use connection::Connection;
mod host;
mod lifecycle;
pub use lifecycle::{list_sessions, probe};
mod modes;
pub use modes::{SessionMode, SessionModeId, SessionModeState};
mod state;
pub use state::*;
mod recovery;
pub use recovery::{McpConnection, McpMonitor};
mod permissions;
mod turn;

pub use super::limits::Limits;
use crate::{
    Error, OpenMode, OpenedSession,
    adapters::{AcpV1, mcp::McpServer},
};
pub use agent_client_protocol::{AcpAgentConfig, v1::schema::StopReason};
use agent_client_protocol::{Agent, v1::ActiveSession};
use host::Host;
pub use host::{CreateElicitationRequest, Field, FormAnswer, FormHandler};
use permissions::Approvals;
pub use permissions::{
    McpToolApproval, PermissionMode, Permissions, RequestPermissionRequest, Review,
};
use std::path::Path;

/// Explicit per-session settings. Passing only Limits uses the defaults below.
#[derive(Default)]
pub struct SessionOptions {
    /// Setup, turn and cancellation bounds.
    pub limits: Limits,
    /// Trusted descriptors passed to the agent for new and restored sessions.
    pub mcp_servers: Vec<McpServer>,
    /// Host review, session memory or automatic one-time grants.
    pub permissions: Permissions,
    /// Answer interactive forms independently from permission decisions.
    pub forms: Option<FormHandler>,
}

impl From<Limits> for SessionOptions {
    fn from(limits: Limits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }
}

type Stream = ActiveSession<'static, Agent>;

/// A live session borrowed by the host for the lifetime of a single connection.
pub struct Conversation {
    opened: OpenedSession,
    route: Option<recovery::Route>,
    backend: AcpV1,
    cwd: std::path::PathBuf,
    host: Host,
    limits: Limits,
}

impl Conversation {
    /// Text and links are baseline. Other inputs require explicit agent support.
    pub fn prompt_capabilities(&self) -> &crate::prompt::PromptCapabilities {
        self.backend.prompt_capabilities()
    }

    /// Includes the actual opening method, so fallback to creation stays visible.
    pub fn opened(&self) -> &OpenedSession {
        &self.opened
    }
}

/// Run a host callback on a new, supervised ACP connection. The callback can
/// submit multiple serial turns. Returning from it closes the connection.
///
/// Use a trusted executable: it inherits the host process environment. The
/// absolute directory is sent to the peer as the ACP workspace. After transport
/// loss, reconnect with `RestoreOnly` and the saved ID. No prompt is replayed.
/// Requires a Tokio runtime with time enabled.
pub async fn with_session<T>(
    agent: AcpAgentConfig,
    cwd: &Path,
    mode: OpenMode<'_>,
    options: impl Into<SessionOptions>,
    run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut connection = Connection::open(agent, cwd, mode, options).await?;
    let outcome = connection.run(run).await;
    let closed = connection.disconnect().await;
    if outcome.is_ok() {
        closed?;
    }
    outcome
}
