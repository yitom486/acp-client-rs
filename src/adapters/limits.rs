use std::time::Duration;

/// Bounds on setup, individual prompts and cooperative cancellation.
/// Process shutdown is bounded separately by the adapter.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Handshake and all session opening attempts combined.
    pub setup: Duration,
    /// Total deadline for a single prompt, including time spent streaming.
    pub turn: Duration,
    /// Optional maximum silence after sending a prompt, excluding host review time.
    /// None or zero disables idle expiry. The absolute turn deadline always applies.
    pub idle: Option<Duration>,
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
            idle: None,
            cancel_grace: Duration::from_secs(2),
            text_bytes: 4 * 1024 * 1024,
        }
    }
}

// Only active-turn activity extends this deadline, never the absolute deadline.
pub(super) struct Idle {
    interval: Option<Duration>,
    deadline: Option<tokio::time::Instant>,
}
impl Idle {
    pub fn new(interval: Option<Duration>) -> Self {
        let mut idle = Self {
            interval: interval.filter(|d| !d.is_zero()),
            deadline: None,
        };
        idle.reset();
        idle
    }
    pub fn reset(&mut self) {
        self.deadline = self
            .interval
            .and_then(|d| tokio::time::Instant::now().checked_add(d));
    }
    pub async fn expired(&self) {
        match self.deadline {
            Some(deadline) => tokio::time::sleep_until(deadline).await,
            None => std::future::pending().await,
        }
    }
}
