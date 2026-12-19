//! Bounded, per-conversation observation. No task or background reader is started.
pub use agent_client_protocol::v1::schema::ToolCallStatus;
use tokio::sync::broadcast;

/// Live metadata only. Existing callbacks remain the source of text and detailed tool events.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionEvent {
    /// Bytes delivered to the assistant text callback.
    Output {
        /// Size of this UTF-8 chunk.
        bytes: usize,
    },
    /// Tool activity, without arguments, command lines or results.
    Tool {
        /// Provider item ID for correlation within this session.
        id: String,
        /// A known status, or None for progress without a status change.
        status: Option<ToolCallStatus>,
    },
    /// Latest context occupancy when the provider reports both values.
    Context {
        /// Tokens currently used.
        used: u64,
        /// Context window size in tokens.
        capacity: u64,
    },
    /// Standard ACP replaced its slash-command catalog.
    CommandsChanged {
        /// Number of commands in the new snapshot.
        count: usize,
    },
    /// Standard ACP replaced its current configuration options.
    ConfigChanged,
    /// Codex account metadata changed. Read the current account separately.
    AccountChanged,
    /// A sparse Codex rate-limit update arrived. Fetch a complete snapshot if needed.
    RateLimitsChanged,
}

/// One receiver per subscriber. A lagging subscriber gets RecvError::Lagged.
/// Dropping the receiver unsubscribes it without affecting the session.
pub type Subscription = broadcast::Receiver<SessionEvent>;

#[derive(Clone)]
pub(super) struct Events(broadcast::Sender<SessionEvent>);
impl Default for Events {
    fn default() -> Self {
        Self(broadcast::channel(64).0)
    }
}
impl Events {
    pub fn subscribe(&self) -> Subscription {
        self.0.subscribe()
    }
    pub fn publish(&self, event: SessionEvent) {
        let _ = self.0.send(event);
    }
}
