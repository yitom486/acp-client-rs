//! Keep the SDK driver and one conversation together across host calls.
use super::{
    AcpAgentConfig, AcpV1, Approvals, Conversation, Host, SessionOptions, recovery, state,
};
use crate::{Error, OpenMode, OpenedSession, open_session};
use agent_client_protocol::{AcpAgent, Client};
use futures_util::{FutureExt, future::Shared};
use std::{path::Path, pin::Pin};
use tokio::sync::oneshot;

type Driver = Pin<Box<dyn Future<Output = Result<(), agent_client_protocol::Error>> + Send>>;

/// One exclusive session on a caller-owned Tokio runtime. No task or thread is
/// spawned by this handle. Keep it on the same runtime and poll it via `run`.
/// Await `disconnect` before releasing the worker. Drop is emergency cleanup.
#[must_use = "retain the connection and await disconnect when done"]
pub struct Connection {
    pub(super) chat: Conversation,
    pub(super) transport: Transport,
    pub(super) caps: agent_client_protocol::v1::schema::ClientCapabilities,
}

pub(super) struct Transport {
    driver: Option<Shared<Driver>>,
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
        Self::open_authenticated(agent, cwd, mode, options, None).await
    }

    /// Optionally authenticate using one advertised agent method on the same connection.
    pub async fn open_authenticated(
        agent: AcpAgentConfig,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: impl Into<SessionOptions>,
        method: Option<&str>,
    ) -> Result<Self, Error> {
        Self::open_with_services(agent, cwd, mode, options, method, Default::default()).await
    }
    /// Configure explicit per-connection host services before negotiating capabilities.
    pub async fn open_with_services(
        agent: AcpAgentConfig,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: impl Into<SessionOptions>,
        method: Option<&str>,
        services: super::ClientServices,
    ) -> Result<Self, Error> {
        let caps = services.capabilities()?;
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        let SessionOptions {
            limits,
            mcp_servers,
            permissions,
            forms,
        } = options.into();
        let extensions = super::extensions::Router::default();
        let dialect = services.dialect;
        let notifications = super::notifications::Notifications::default();
        let mut host = Host {
            notifications: notifications.clone(),
            extensions: extensions.clone(),
            services,
            state: state::State::default(),
            approvals: Approvals::new(permissions, &mcp_servers)?,
            forms,
        };
        host.state.dialect = dialect;
        notifications.watch(&host.state.events);
        let (ready, context) = oneshot::channel();
        let (stop, stopped) = oneshot::channel();
        let mut driver: Driver = Box::pin(
            Client
                .v1()
                .on_receive_dispatch(
                    async move |msg: agent_client_protocol::v1::Dispatch, _| {
                        if let agent_client_protocol::Dispatch::Notification(ref n) = msg
                            && notifications.receive(n)
                        {
                            return Ok(agent_client_protocol::Handled::Yes);
                        }
                        extensions.route(msg)
                    },
                    agent_client_protocol::on_receive_dispatch!(),
                )
                .connect_with(AcpAgent::new(agent), async move |cx| {
                    if ready.send(cx).is_ok() {
                        let _ = stopped.await;
                    }
                    Ok(())
                }),
        );
        let caps = host.capabilities(caps);
        let setup = async {
            let cx = context.await.map_err(|_| Error::Disconnected)?;
            let backend = AcpV1::initialize_with(cx.clone(), caps.clone())
                .await?
                .with_mcp_servers(mcp_servers)?;
            #[cfg(feature = "runtimes")]
            let backend = backend.with_initial(host.services.initial.take())?;
            host.notifications
                .negotiated(&backend.info().agent_capabilities);
            if let Some(method) = method {
                super::account::authenticate_on(&cx, backend.info(), method).await?;
            }
            host.services.configure(&cx, backend.info()).await?;
            Box::pin(Conversation::attach(backend, host, cwd, mode, limits)).await
        };
        let result = tokio::select! {
            _ = &mut driver => return Err(Error::Disconnected),
            result = tokio::time::timeout(limits.setup, setup) => result.unwrap_or(Err(Error::TimedOut)),
        };
        match result {
            Ok(chat) => Ok(Self {
                chat,
                caps,
                transport: Transport {
                    driver: Some(driver.shared()),
                    stop,
                },
            }),
            Err(error) => {
                let _ = stop.send(());
                let _ = driver.await;
                Err(error)
            }
        }
    }

    /// Inspect current snapshots or register event handlers. Use run to drive IO.
    pub fn conversation(&self) -> &Conversation {
        &self.chat
    }

    #[cfg(feature = "runtimes")]
    pub(crate) fn conversation_mut(&mut self) -> &mut Conversation {
        &mut self.chat
    }

    /// Confirmed remote identity, including the actual opening method.
    pub fn opened(&self) -> &OpenedSession {
        self.chat.opened()
    }

    /// Whether the transport driver is still running and the session route stays attached.
    /// Performs a single non-blocking poll on the transport driver to detect idle child exits.
    pub fn is_live(&mut self) -> bool {
        if !self.chat.is_attached() {
            return false;
        }
        if self.transport.poll_ended() {
            self.chat.route = None;
            return false;
        }
        true
    }

    /// Drive SDK I/O alongside a host operation. Never automatically replay it.
    /// Await prompt cancellation before attempting to reuse a connection.
    pub async fn run<T>(
        &mut self,
        run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if self.chat.route.is_none() {
            return Err(Error::SessionClosed);
        }
        let result = self.transport.drive(run(&mut self.chat)).await;
        if self.transport.driver.is_none() {
            self.chat.route = None;
        }
        result
    }

    /// Shut down the transport and await SDK cleanup. Does not archive or delete
    /// the session. Call Conversation::close via run first for a protocol close.
    pub async fn disconnect(self) -> Result<(), Error> {
        drop(self.chat);
        self.transport.disconnect().await
    }
}

impl Conversation {
    pub(super) async fn attach(
        mut backend: AcpV1,
        mut host: Host,
        cwd: &Path,
        mode: OpenMode<'_>,
        limits: super::Limits,
    ) -> Result<Self, Error> {
        let opened = open_session(&mut backend, cwd, mode).await?;
        let stream = backend.take_session().ok_or(Error::SessionClosed)?;
        host.state.options = backend.config_options().to_vec();
        host.state.modes.refresh(backend.session_modes())?;
        Ok(Self {
            opened,
            ended_by_peer: false,
            host,
            route: Some(recovery::Route::new(stream)),
            backend,
            cwd: cwd.to_owned(),
            limits,
        })
    }
}

impl Transport {
    #[cfg(feature = "runtimes")]
    pub(super) fn watcher(&self) -> Result<futures_util::future::BoxFuture<'static, Error>, Error> {
        let driver = self.driver.clone().ok_or(Error::SessionClosed)?;
        Ok(Box::pin(async move {
            let _ = driver.await;
            Error::Disconnected
        }))
    }
    pub(super) fn ended(&self) -> bool {
        self.driver
            .as_ref()
            .is_none_or(|driver| driver.peek().is_some())
    }
    pub(super) fn poll_ended(&mut self) -> bool {
        let Some(driver) = self.driver.as_ref() else {
            return true;
        };
        if driver.peek().is_some() || driver.clone().now_or_never().is_some() {
            self.driver = None;
            return true;
        }
        false
    }
    pub(super) async fn drive<T>(
        &mut self,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let driver = self.driver.as_mut().ok_or(Error::SessionClosed)?;
        tokio::select! {
            biased;
            _ = driver => {
                self.driver = None;
                Err(Error::Disconnected)
            }
            result = operation => result,
        }
    }

    pub(super) async fn disconnect(self) -> Result<(), Error> {
        let _ = self.stop.send(());
        if let Some(driver) = self.driver {
            driver.await.map_err(|_| Error::Disconnected)?;
        }
        Ok(())
    }
}
