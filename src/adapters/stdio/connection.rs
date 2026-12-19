//! Keep the SDK driver and one conversation together across host calls.
use super::{
    AcpAgentConfig, AcpV1, Approvals, Conversation, Host, SessionOptions, recovery, state,
};
use crate::{Error, OpenMode, OpenedSession, open_session};
use agent_client_protocol::{AcpAgent, Client};
use std::{path::Path, pin::Pin};
use tokio::sync::oneshot;

type Driver = Pin<Box<dyn Future<Output = Result<(), agent_client_protocol::Error>> + Send>>;

/// One exclusive session on a caller-owned Tokio runtime. No task or thread is
/// spawned by this handle. Keep it on the same runtime and poll it via `run`.
/// Await `disconnect` before releasing the worker. Drop is emergency cleanup.
#[must_use = "retain the connection and await disconnect when done"]
pub struct Connection {
    chat: Conversation,
    driver: Option<Driver>,
    stop: oneshot::Sender<()>,
}

impl Connection {
    /// Start a trusted executable and open exactly one conversation. Use a new
    /// connection when changing workspace, owner, topic or client configuration.
    pub async fn open(
        agent: AcpAgentConfig,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: impl Into<SessionOptions>,
    ) -> Result<Self, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        let SessionOptions {
            limits,
            mcp_servers,
            permissions,
            forms,
        } = options.into();
        let mut host = Host {
            state: state::State::default(),
            approvals: Approvals::new(permissions, &mcp_servers)?,
            forms,
        };
        let (ready, context) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let mut driver: Driver = Box::pin(Client.v1().connect_with(
            AcpAgent::new(agent),
            async move |cx| {
                if ready.send(cx).is_ok() {
                    let _ = stopped.await;
                }
                Ok(())
            },
        ));
        let setup = async {
            let cx = context.await.map_err(|_| Error::Disconnected)?;
            let mut backend = AcpV1::initialize_with(cx, host.capabilities())
                .await?
                .with_mcp_servers(mcp_servers)?;
            let opened = open_session(&mut backend, cwd, mode).await?;
            let stream = backend.take_session().ok_or(Error::SessionClosed)?;
            host.state.options = backend.config_options().to_vec();
            host.state.modes.refresh(backend.session_modes())?;
            Ok::<_, Error>(Conversation {
                opened,
                host,
                route: Some(recovery::Route::new(stream)),
                backend,
                cwd: cwd.to_owned(),
                limits,
            })
        };
        let result = tokio::select! {
            _ = &mut driver => return Err(Error::Disconnected),
            result = tokio::time::timeout(limits.setup, setup) => result.unwrap_or(Err(Error::TimedOut)),
        };
        match result {
            Ok(chat) => Ok(Self {
                chat,
                driver: Some(driver),
                stop,
            }),
            Err(error) => {
                let _ = stop.send(());
                let _ = driver.await;
                Err(error)
            }
        }
    }

    /// Confirmed remote identity, including the actual opening method.
    pub fn opened(&self) -> &OpenedSession {
        self.chat.opened()
    }

    /// Drive SDK I/O alongside a host operation. Never automatically replay it.
    /// Await prompt cancellation before attempting to reuse a connection.
    pub async fn run<T>(
        &mut self,
        run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let driver = self.driver.as_mut().ok_or(Error::SessionClosed)?;
        if self.chat.route.is_none() {
            return Err(Error::SessionClosed);
        }
        tokio::select! {
            biased;
            _ = driver => {
                self.driver = None;
                self.chat.route = None;
                Err(Error::Disconnected)
            }
            result = run(&mut self.chat) => result,
        }
    }

    /// Shut down the transport and await SDK cleanup. Does not archive or delete
    /// the session. Call Conversation::close via run first for a protocol close.
    pub async fn disconnect(self) -> Result<(), Error> {
        drop(self.chat);
        let _ = self.stop.send(());
        if let Some(driver) = self.driver {
            driver.await.map_err(|_| Error::Disconnected)?;
        }
        Ok(())
    }
}
