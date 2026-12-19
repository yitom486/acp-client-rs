//! Multiple ACP sessions in one workspace with one supervised child.
use super::{
    AcpV1, Approvals, ClientServices, Connection, Conversation, Dialect, Host, SessionOptions,
    connection::Transport, extensions::Router, notifications::Notifications, state::State,
};
use crate::{Error, OpenMode, OpenedSession};
use agent_client_protocol::v1::schema::ClientCapabilities;
use std::{collections::HashSet, path::PathBuf};

/// One authority, workspace, authentication context and protocol handshake.
/// Only use with an agent known to support multiple live sessions. A child exit
/// affects every session. No prompt or creation request is retried automatically.
#[must_use = "await disconnect to release the shared child"]
pub struct SessionGroup {
    transport: Transport,
    backend: AcpV1,
    cwd: PathBuf,
    caps: ClientCapabilities,
    dialect: Dialect,
    notifications: Notifications,
    extensions: Router,
    chats: Vec<Conversation>,
    abandoned: HashSet<String>,
    usable: bool,
}

impl Connection {
    /// Keep the current session and make the transport available to sibling
    /// sessions. Sessionless vendor requests are disabled from here on.
    pub fn into_sessions(self) -> SessionGroup {
        let Self {
            chat,
            transport,
            caps,
        } = self;
        let usable = !transport.ended() && !chat.backend.disconnected();
        chat.host.extensions.share();
        SessionGroup {
            transport,
            backend: chat.backend.sibling(),
            cwd: chat.cwd.clone(),
            caps,
            dialect: chat.host.services.dialect,
            notifications: chat.host.notifications.clone(),
            extensions: chat.host.extensions.clone(),
            chats: vec![chat],
            abandoned: HashSet::new(),
            usable,
        }
    }
}

impl SessionGroup {
    #[cfg(feature = "runtimes")]
    pub(crate) async fn list_page(
        &mut self,
        req: agent_client_protocol::v1::schema::ListSessionsRequest,
        limits: super::Limits,
    ) -> Result<agent_client_protocol::v1::schema::ListSessionsResponse, Error> {
        if !self.usable {
            return Err(Error::SessionClosed);
        }
        self.transport
            .drive(async {
                tokio::time::timeout(limits.setup, self.backend.list_page(&self.cwd, req))
                    .await
                    .map_err(|_| Error::TimedOut)?
            })
            .await
    }
    /// Actual handshake for this transport, including after releasing its last session.
    pub fn agent_capabilities(&self) -> &agent_client_protocol::v1::schema::AgentCapabilities {
        &self.backend.info().agent_capabilities
    }
    /// Attached identities, including routes awaiting local release.
    pub fn sessions(&self) -> impl Iterator<Item = &OpenedSession> {
        self.chats.iter().map(Conversation::opened)
    }

    fn index(&self, id: &str) -> Option<usize> {
        self.chats.iter().position(|c| c.opened.id == id)
    }

    /// Inspect a live session without driving the transport.
    pub fn conversation(&self, id: &str) -> Result<&Conversation, Error> {
        if !self.usable || self.transport.ended() || self.backend.disconnected() {
            return Err(Error::SessionClosed);
        }
        let chat = &self.chats[self.index(id).ok_or(Error::ResourceNotFound)?];
        chat.route.as_ref().ok_or(Error::SessionClosed)?;
        Ok(chat)
    }

    #[cfg(feature = "runtimes")]
    pub(crate) fn checkout(
        &mut self,
        id: &str,
    ) -> Result<
        (
            Conversation,
            futures_util::future::BoxFuture<'static, Error>,
        ),
        Error,
    > {
        self.conversation(id)?;
        let driver = self.transport.watcher()?;
        let i = self.index(id).ok_or(Error::ResourceNotFound)?;
        // Reserve the ID until the conversation is returned, including cancelled opens.
        self.abandoned.insert(id.into());
        Ok((self.chats.swap_remove(i), driver))
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn checkin(&mut self, chat: Conversation) {
        self.abandoned.remove(&chat.opened.id);
        self.chats.push(chat);
    }

    /// Attach an independent session using the original workspace and agent.
    /// Each session supplies fresh permissions, monitors, limits and forms.
    pub async fn open(
        &mut self,
        mode: OpenMode<'_>,
        options: impl Into<SessionOptions>,
    ) -> Result<OpenedSession, Error> {
        self.open_with_services(mode, options, ClientServices::default())
            .await
    }

    /// Supply session-specific callbacks matching the capabilities advertised at
    /// initialization. Provider changes and a second authentication are not allowed.
    pub async fn open_with_services(
        &mut self,
        mode: OpenMode<'_>,
        options: impl Into<SessionOptions>,
        services: ClientServices,
    ) -> Result<OpenedSession, Error> {
        if !self.usable {
            return Err(Error::SessionClosed);
        }
        if let OpenMode::RestoreOnly(id) | OpenMode::RestoreOrCreate(id) = mode {
            if self.abandoned.contains(id.trim()) {
                return Err(Error::SessionClosed);
            }
            if self.index(id.trim()).is_some() {
                return Err(Error::SessionAlreadyOpen);
            }
        }
        if services.changes_provider() {
            return Err(Error::Configuration);
        }
        let SessionOptions {
            limits,
            mcp_servers,
            permissions,
            forms,
        } = options.into();
        let mut host = Host {
            notifications: self.notifications.clone(),
            extensions: self.extensions.clone(),
            services: services.dialect(self.dialect),
            state: State::default(),
            approvals: Approvals::new(permissions, &mcp_servers)?,
            forms,
        };
        host.state.dialect = self.dialect;
        if host.capabilities(host.services.capabilities()?) != self.caps {
            return Err(Error::Configuration);
        }
        let backend = self.backend.sibling().with_mcp_servers(mcp_servers)?;
        #[cfg(feature = "runtimes")]
        let backend = backend.with_initial(host.services.initial.take())?;
        // A dropped setup or timeout can leave a late, ambiguous session route.
        // Do not risk binding it to a different owner on this connection.
        self.usable = false;
        let result = self
            .transport
            .drive(async {
                tokio::time::timeout(
                    limits.setup,
                    Conversation::attach(backend, host, &self.cwd, mode, limits),
                )
                .await
                .map_err(|_| Error::TimedOut)?
            })
            .await;
        let chat = match result {
            Ok(chat)
                if self.index(&chat.opened.id).is_some()
                    || self.abandoned.contains(&chat.opened.id) =>
            {
                return Err(Error::SessionMismatch);
            }
            Ok(chat) => chat,
            Err(e) => {
                self.usable = !self.backend.disconnected()
                    && !matches!(
                        e,
                        Error::TimedOut
                            | Error::Disconnected
                            | Error::SessionMismatch
                            | Error::InvalidResponse
                            | Error::SessionClosed
                    );
                return Err(e);
            }
        };
        self.usable = true;
        self.notifications.watch(&chat.host.state.events);
        let opened = chat.opened.clone();
        self.chats.push(chat);
        Ok(opened)
    }

    /// Drive one selected conversation and the shared transport.
    pub async fn run<T>(
        &mut self,
        id: &str,
        run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.run_many([id], async move |[chat]| run(chat).await)
            .await
    }

    /// Borrow distinct live sessions in argument order. Use tokio::join! inside
    /// the callback to drive independent prompts without background tasks.
    pub async fn run_many<T, const N: usize>(
        &mut self,
        ids: [&str; N],
        run: impl AsyncFnOnce([&mut Conversation; N]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if !self.usable {
            return Err(Error::SessionClosed);
        }
        if N == 0 {
            return Err(Error::Configuration);
        }
        let mut indices = [0; N];
        for (i, id) in ids.into_iter().enumerate() {
            let index = self.index(id).ok_or(Error::ResourceNotFound)?;
            self.chats[index]
                .route
                .as_ref()
                .ok_or(Error::SessionClosed)?;
            indices[i] = index;
        }
        let chats = self
            .chats
            .get_disjoint_mut(indices)
            .map_err(|_| Error::SessionAlreadyOpen)?;
        let result = self.transport.drive(run(chats)).await;
        if self.transport.ended() || self.backend.disconnected() {
            self.usable = false;
            // Discard the unusable subscriptions, but keep the local IDs until
            // explicit release. Transport failure is not a remote session close.
            for chat in &mut self.chats {
                chat.route = None;
            }
        }
        result
    }

    /// Drop the local subscription only. Call Conversation::close first if the
    /// peer should release resources. This never archives or deletes history.
    pub fn release(&mut self, id: &str) -> Result<(), Error> {
        let index = self.index(id).ok_or(Error::ResourceNotFound)?;
        let chat = self.chats.swap_remove(index);
        if chat.route.is_none() && !chat.ended_by_peer {
            // A late response or update from an abandoned turn still has this ID.
            self.abandoned.insert(chat.opened.id);
        }
        Ok(())
    }

    /// Drop all routes before shutting down the only transport.
    pub async fn disconnect(self) -> Result<(), Error> {
        drop(self.chats);
        drop(self.backend);
        self.transport.disconnect().await
    }
}
