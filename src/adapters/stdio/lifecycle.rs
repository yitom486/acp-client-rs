use super::{AcpAgentConfig, AcpV1, Conversation, Limits};
use crate::{
    Error,
    adapters::{
        acp_v1::classify,
        sessions::{self, SessionPage, SessionSummary},
    },
};
use agent_client_protocol::{
    AcpAgent, Client,
    v1::schema::{
        ArchiveSessionRequest, CloseSessionRequest, DeleteSessionRequest, ForkSessionRequest,
        ListSessionsRequest, SessionArchiveFilter,
    },
};
use std::path::Path;
use tokio::time::timeout;

/// Negotiate ACP v1 with a trusted program, returning its declared implementation,
/// authentication methods and capabilities without opening a session or logging in.
pub async fn probe(
    agent: AcpAgentConfig,
    limits: Limits,
) -> Result<agent_client_protocol::v1::schema::InitializeResponse, Error> {
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            Ok(timeout(
                limits.setup,
                AcpV1::handshake(
                    &cx,
                    agent_client_protocol::v1::schema::ClientCapabilities::new(),
                ),
            )
            .await
            .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

/// Open a short-lived connection for one page of this workspace. Never creates a session.
pub async fn list_sessions(
    agent: AcpAgentConfig,
    cwd: &Path,
    archived: bool,
    cursor: Option<&str>,
    limits: Limits,
) -> Result<SessionPage, Error> {
    sessions::validate(cwd, cursor)?;
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            let read = async {
                let backend = AcpV1::initialize(cx.clone()).await?;
                let caps = backend.session_capabilities();
                if caps.list.is_none() || (archived && caps.archive.is_none()) {
                    return Err(Error::MethodNotFound);
                }
                let mut request = ListSessionsRequest::new()
                    .cwd(cwd.to_owned())
                    .cursor(cursor.map(str::to_owned));
                if archived {
                    request = request.archived(SessionArchiveFilter::Only);
                }
                let page = cx
                    .send_request(request)
                    .block_task()
                    .await
                    .map_err(classify)?;
                let mut sessions = Vec::new();
                for s in page.sessions {
                    if s.cwd != cwd || s.archived.is_some_and(|a| a != archived) {
                        return Err(Error::InvalidResponse);
                    }
                    sessions.push(SessionSummary {
                        id: s.session_id.to_string(),
                        title: s.title,
                    });
                }
                SessionPage {
                    sessions,
                    next_cursor: page.next_cursor,
                }
                .checked(cursor)
            };
            Ok(timeout(limits.setup, read)
                .await
                .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

enum End {
    Close,
    Archive,
    Delete,
}
impl Conversation {
    /// The agent's advertised session methods. Specific calls can still be refused.
    pub fn session_capabilities(&self) -> &agent_client_protocol::v1::schema::SessionCapabilities {
        self.backend.session_capabilities()
    }
    /// Fork at the tip with the same workspace and server descriptors. The parent stays active.
    /// Use the returned ID in a separate connection when the agent supports restoration.
    pub async fn fork(&mut self) -> Result<String, Error> {
        if self.session_capabilities().fork.is_none() {
            return Err(Error::MethodNotFound);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &route.stream;
        let request = ForkSessionRequest::new(stream.session_id().clone(), &self.cwd)
            .mcp_servers(self.backend.servers.clone());
        let result = timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify);
        // A correlated refusal (for example, an empty parent) has not
        // invalidated the parent's SDK route. Never retry the fork.
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                self.route = Some(route);
                return Err(error);
            }
        };
        let id = result.session_id.to_string();
        if id.trim().is_empty() || id == self.opened.id {
            return Err(Error::InvalidResponse);
        }
        self.route = Some(route);
        Ok(id)
    }
    /// Ask the provider to release the current session without deleting it.
    pub async fn close(&mut self) -> Result<(), Error> {
        self.end(End::Close).await
    }
    /// Explicitly archive the current session when supported.
    pub async fn archive(&mut self) -> Result<(), Error> {
        self.end(End::Archive).await
    }
    /// Explicitly delete the current session. This may be irreversible.
    pub async fn delete(&mut self) -> Result<(), Error> {
        self.end(End::Delete).await
    }
    async fn end(&mut self, action: End) -> Result<(), Error> {
        let caps = self.session_capabilities();
        let supported = match action {
            End::Close => caps.close.is_some(),
            End::Archive => caps.archive.is_some(),
            End::Delete => caps.delete.is_some(),
        };
        if !supported {
            return Err(Error::MethodNotFound);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &route.stream;
        let cx = stream.connection();
        let id = stream.session_id().clone();
        let result = timeout(self.limits.setup, async {
            match action {
                End::Close => cx
                    .send_request(CloseSessionRequest::new(id))
                    .block_task()
                    .await
                    .map(|_| ()),
                End::Archive => cx
                    .send_request(ArchiveSessionRequest::new(id))
                    .block_task()
                    .await
                    .map(|_| ()),
                End::Delete => cx
                    .send_request(DeleteSessionRequest::new(id))
                    .block_task()
                    .await
                    .map(|_| ()),
            }
        })
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify);
        if sessions::refused(&result) {
            self.route = Some(route);
        }
        result
    }
}
