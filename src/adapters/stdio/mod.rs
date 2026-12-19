//! Scoped, single-session stdio client for trusted local executables.
//! The SDK owns the child and its pipes. Nothing is started at import time.

mod turn;

use crate::{Error, OpenMode, OpenedSession, adapters::AcpV1, open_session};
use agent_client_protocol::{AcpAgent, Agent, Client, v1::ActiveSession};
pub use agent_client_protocol::{AcpAgentConfig, v1::schema::StopReason};
use std::{path::Path, time::Duration};

/// Bounds on setup, individual prompts and cooperative cancellation.
/// Process shutdown has its own bounded grace period in the SDK.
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

type Stream = ActiveSession<'static, Agent>;

/// A live session borrowed by the host for the lifetime of a single connection.
pub struct Conversation {
    opened: OpenedSession,
    stream: Option<Stream>,
    limits: Limits,
}

impl Conversation {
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
    limits: Limits,
    run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
) -> Result<T, Error> {
    if !cwd.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            let setup = async {
                let mut backend = AcpV1::initialize(cx).await?;
                let opened = open_session(&mut backend, cwd, mode).await?;
                let stream = backend.take_session().ok_or(Error::SessionClosed)?;
                Ok::<_, Error>(Conversation {
                    opened,
                    stream: Some(stream),
                    limits,
                })
            };
            Ok(match tokio::time::timeout(limits.setup, setup).await {
                Err(_) => Err(Error::TimedOut),
                Ok(Err(err)) => Err(err),
                Ok(Ok(mut conversation)) => run(&mut conversation).await,
            })
        })
        .await
        .map_err(|_| Error::Disconnected)?
}
