use thiserror::Error;

/// Restoration methods negotiated on this connection. New sessions are baseline ACP.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Can reconnect without replaying the transcript.
    pub resume: bool,
    /// Can load a session, potentially replaying history.
    pub load: bool,
}

/// Caller intent. Creating a replacement session always requires explicit consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenMode<'a> {
    /// Start an independent conversation.
    New,
    /// Fail if this exact session cannot be recovered.
    RestoreOnly(&'a str),
    /// Permit creation after the requested session is definitively unavailable.
    RestoreOrCreate(&'a str),
}

/// One operation performed by a backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Create an independent session.
    New,
    /// Resume an existing session without history replay.
    Resume,
    /// Load an existing session with history replay.
    Load,
}

/// Identifies the session and makes fallback to creation visible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedSession {
    /// The identifier confirmed by the backend.
    pub id: String,
    /// The operation that succeeded.
    pub method: Method,
}

/// Stable failure categories. Provider error details may contain workspace data.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The caller passed a relative working directory.
    #[error("the working directory must be absolute")]
    RelativeDirectory,
    /// The requested or returned session identifier was blank.
    #[error("empty session identifier")]
    EmptySessionId,
    /// A provider returned a different session on restore.
    #[error("the returned session does not match the requested session")]
    SessionMismatch,
    /// This connection already has a route for the requested session.
    #[error("session already attached")]
    SessionAlreadyOpen,
    /// The negotiated protocol is incompatible.
    #[error("unsupported protocol version")]
    ProtocolVersion,
    /// No compatible restoration method is available.
    #[error("session restoration is unsupported")]
    RestoreUnsupported,
    /// Malformed, ambiguous or duplicate MCP configuration.
    #[error("invalid MCP configuration")]
    InvalidMcp,
    /// Required tools could not be verified on a live connection.
    #[error("required MCP tools unavailable")]
    McpUnavailable,
    /// The peer did not advertise the requested MCP transport.
    #[error("unsupported MCP transport")]
    UnsupportedMcp,
    /// The peer rejected this RPC method.
    #[error("method not supported")]
    MethodNotFound,
    /// The peer reported that the requested resource is missing.
    #[error("resource not found")]
    ResourceNotFound,
    /// The caller must handle authentication before trying again.
    #[error("authentication required")]
    AuthenticationRequired,
    /// The request has been cancelled.
    #[error("request cancelled")]
    Cancelled,
    /// Transport or provider failure with no safe automatic retry.
    #[error("agent RPC failed (code {0})")]
    Rpc(i32),
    /// The peer sent malformed data or violated message ordering.
    #[error("invalid agent response")]
    InvalidResponse,
    /// The agent ended the turn unsuccessfully.
    #[error("agent turn failed")]
    TurnFailed,
    /// Configuration was invalid or the server did not honor the requested settings.
    #[error("agent configuration mismatch")]
    Configuration,
    /// The stdio connection could not start or closed unexpectedly.
    #[error("agent connection unavailable")]
    Disconnected,
    /// A deadline expired during initialization or a turn.
    #[error("agent operation timed out")]
    TimedOut,
    /// A quiet turn exceeded the configured idle limit and was cancelled.
    #[error("agent turn idle timeout")]
    IdleTimedOut,
    /// The peer did not confirm cancellation or the notification could not be sent.
    #[error("agent cancellation unconfirmed")]
    CancelUnconfirmed,
    /// An abandoned or failed turn requires a fresh connection.
    #[error("session is no longer usable")]
    SessionClosed,
    /// Input failed validation before the request was sent.
    #[error("prompt must contain text or an attachment")]
    EmptyPrompt,
    /// Invalid MIME type, base64 payload or resource descriptor.
    #[error("invalid prompt content block")]
    InvalidBlock,
    /// This model or adapter cannot forward the given content type intact.
    #[error("unsupported prompt block: {0}")]
    UnsupportedBlock(&'static str),
    /// The server did not confirm support for this input on the selected model.
    #[error("unconfirmed model support for prompt block: {0}")]
    UnconfirmedBlock(&'static str),
    /// The content array or final native request exceeded the transport limit.
    #[error("agent input limit exceeded")]
    InputLimit,
    /// A per-turn stream limit was exceeded.
    #[error("agent output limit exceeded")]
    OutputLimit,
}
