use std::time::Duration;

/// Bounds on setup, individual prompts and cooperative cancellation.
/// Process shutdown is bounded separately by the adapter.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Handshake and all session opening attempts combined.
    pub setup: Duration,
    /// Total deadline for a single prompt, including time spent streaming.
    pub turn: Duration,
    /// Time to wait for the peer to confirm a cancelled prompt.
    pub cancel_grace: Duration,
    /// Maximum cumulative UTF-8 bytes of assistant text delivered per turn.
    pub text_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            setup: Duration::from_secs(30),
            turn: Duration::from_secs(300),
            cancel_grace: Duration::from_secs(2),
            text_bytes: 4 * 1024 * 1024,
        }
    }
}
