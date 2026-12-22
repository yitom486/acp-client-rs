//! Scoped stdio connections for one or more sessions on a trusted local executable.
//! The SDK owns the child and its pipes. Nothing is started at import time.

mod account;
mod controls;
pub use controls::{AcpControls, Setting};
mod cursor;
pub use cursor::SessionCursor;
mod services;
pub use account::{
    auth_status, authenticate, list_providers, logout, quota_status, session_options, unarchive,
};
pub use services::{ClientServices, ToolDiffSnapshot};
mod extensions;
pub use extensions::Question;
mod dialect;
pub use super::runtime::Dialect;
mod connection;
pub use connection::Connection;
mod group;
pub use group::SessionGroup;
mod host;
mod lifecycle;
#[cfg(feature = "runtimes")]
pub(crate) use lifecycle::{list_page, unarchive_session};
pub use lifecycle::{list_sessions, probe, session_title};
mod modes;
mod notifications;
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
    ended_by_peer: bool,
    route: Option<recovery::Route>,
    backend: AcpV1,
    cwd: std::path::PathBuf,
    host: Host,
    limits: Limits,
}

impl Conversation {
    #[cfg(feature = "runtimes")]
    pub(crate) fn prompt_response(
        &self,
        reason: StopReason,
    ) -> agent_client_protocol::v1::schema::PromptResponse {
        agent_client_protocol::v1::schema::PromptResponse::new(reason)
            .usage(self.token_usage().cloned())
            .meta(self.host.state.reply_meta.clone())
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn open_snapshot(
        &self,
    ) -> Option<&agent_client_protocol::v1::schema::NewSessionResponse> {
        self.backend.snapshot.as_ref()
    }
    /// Observed child activity for this session, oldest update first.
    pub fn children(&self) -> Vec<super::events::ChildSession> {
        self.host.state.events.children()
    }
    /// Select vendor interpretation explicitly. Never infer it from an untrusted peer name.
    pub fn set_dialect(&mut self, dialect: Dialect) {
        self.host.state.dialect = dialect;
    }
    #[cfg(feature = "runtimes")]
    pub(super) fn events_mut(&mut self) -> &mut super::events::Events {
        &mut self.host.state.events
    }
    /// Current explicit vendor dialect.
    pub fn dialect(&self) -> Dialect {
        self.host.state.dialect
    }
    /// Whether the current local route is still attached. Does not probe the peer.
    pub fn is_attached(&self) -> bool {
        self.route.is_some() && !self.backend.disconnected()
    }
    /// Whether a tool review callback is installed. Automatic rules are separate.
    pub fn has_reviewer(&self) -> bool {
        self.host.approvals.has_reviewer()
    }
    /// Whether the host explicitly enabled private diff delivery.
    pub fn has_tool_diffs(&self) -> bool {
        self.host.services.diffs.is_some() || self.host.state.events.has_native_observer()
    }
    /// Whether an explicit Cursor question handler is installed.
    pub fn accepts_questions(&self) -> bool {
        self.dialect() == Dialect::Cursor && self.host.services.questions.is_some()
    }
    /// Whether required tools on all monitored services were discovered.
    pub fn mcp_ready(&self) -> Option<bool> {
        self.route
            .as_ref()
            .filter(|r| r.monitored())
            .map(recovery::Route::ready)
    }
    /// Whether the host installed a form handler.
    pub fn accepts_forms(&self) -> bool {
        self.host
            .capabilities(Default::default())
            .elicitation
            .and_then(|e| e.form)
            .is_some()
    }
    /// Only use the vendor command when the agent explicitly advertised it.
    pub fn has_compact_command(&self) -> bool {
        self.host.state.dialect.supports_compact()
            && self
                .available_commands()
                .is_some_and(|cmds| cmds.iter().any(|c| c.name == "compact"))
    }
    /// Handshake data for this exact connection.
    pub fn info(&self) -> &agent_client_protocol::v1::schema::InitializeResponse {
        self.backend.info()
    }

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
    // Scoped sessions may be nested. Keep the SDK setup and the caller's
    // potentially large async callback out of the enclosing future's stack frame.
    let mut connection = Box::pin(Connection::open(agent, cwd, mode, options)).await?;
    let outcome = Box::pin(connection.run(run)).await;
    let closed = connection.disconnect().await;
    if outcome.is_ok() {
        closed?;
    }
    outcome
}
