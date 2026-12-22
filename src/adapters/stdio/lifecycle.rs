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
        ArchiveSessionRequest, CloseSessionRequest, CloseSessionResponse, DeleteSessionRequest,
        ForkSessionRequest, ListSessionsRequest, ListSessionsResponse, SessionArchiveFilter,
        SessionStatus, SessionStatusRequest, SetSessionTitleRequest,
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

// Rust canonicalize returns verbatim Windows paths. ACP peers commonly
// index normal DOS/UNC paths. Preserve device paths that cannot be simplified.
fn list_root(path: &Path) -> &Path {
    #[cfg(windows)]
    {
        dunce::simplified(path)
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// Open a short-lived connection for one page of this workspace. Never creates a session.
pub async fn list_sessions(
    agent: AcpAgentConfig,
    cwd: &Path,
    archived: bool,
    cursor: Option<&str>,
    limits: Limits,
) -> Result<SessionPage, Error> {
    let mut request = ListSessionsRequest::new()
        .cwd(cwd.to_owned())
        .cursor(cursor.map(str::to_owned));
    if archived {
        request = request.archived(SessionArchiveFilter::Only);
    }
    let page = list_page(agent, cwd, request, limits).await?;
    Ok(SessionPage {
        sessions: page
            .sessions
            .into_iter()
            .map(|s| SessionSummary {
                id: s.session_id.to_string(),
                title: s.title,
            })
            .collect(),
        next_cursor: page.next_cursor,
    })
}

/// Look up one bound session in the workspace, following opaque cursors on
/// the same connection. The setup deadline covers all pages together.
pub async fn session_title(
    agent: AcpAgentConfig,
    cwd: &Path,
    id: &str,
    limits: Limits,
) -> Result<Option<String>, Error> {
    sessions::validate(cwd, None)?;
    if id.trim().is_empty() {
        return Err(Error::Configuration);
    }
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            let read = async {
                let backend = AcpV1::initialize(cx).await?;
                let mut cursor = None;
                let mut seen = std::collections::HashSet::new();
                loop {
                    let request = ListSessionsRequest::new().cursor(cursor);
                    let page = backend.list_page(cwd, request).await?;
                    if let Some(entry) = page
                        .sessions
                        .into_iter()
                        .find(|s| s.session_id.0.as_ref() == id)
                    {
                        return Ok(entry.title);
                    }
                    let Some(next) = page.next_cursor else {
                        return Ok(None);
                    };
                    if !seen.insert(next.clone()) {
                        return Err(Error::InvalidResponse);
                    }
                    cursor = Some(next);
                }
            };
            Ok(timeout(limits.setup, read)
                .await
                .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

pub(crate) async fn list_page(
    agent: AcpAgentConfig,
    cwd: &Path,
    request: ListSessionsRequest,
    limits: Limits,
) -> Result<ListSessionsResponse, Error> {
    sessions::validate(cwd, request.cursor.as_deref())?;
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            let read = async {
                let backend = AcpV1::initialize(cx).await?;
                backend.list_page(cwd, request).await
            };
            Ok(timeout(limits.setup, read)
                .await
                .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

#[cfg(feature = "runtimes")]
pub(crate) async fn unarchive_session(
    agent: AcpAgentConfig,
    cwd: &Path,
    request: agent_client_protocol::v1::schema::UnarchiveSessionRequest,
    limits: Limits,
) -> Result<agent_client_protocol::v1::schema::UnarchiveSessionResponse, Error> {
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            Ok(timeout(limits.setup, async {
                let backend = AcpV1::initialize(cx).await?;
                sessions::require_archived(async |cursor| {
                    let req = ListSessionsRequest::new()
                        .archived(SessionArchiveFilter::Only)
                        .cursor(cursor);
                    let page = backend.list_page(cwd, req).await?;
                    Ok((
                        page.sessions
                            .iter()
                            .any(|s| s.session_id == request.session_id),
                        page.next_cursor,
                    ))
                })
                .await?;
                backend
                    .connection
                    .send_request(request)
                    .block_task()
                    .await
                    .map_err(classify)
            })
            .await
            .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

impl AcpV1 {
    pub(super) async fn list_page(
        &self,
        cwd: &Path,
        mut request: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, Error> {
        let caps = self.session_capabilities();
        let archived = match request.archived.as_ref() {
            None | Some(SessionArchiveFilter::Exclude) => Some(false),
            Some(SessionArchiveFilter::Only) => Some(true),
            Some(SessionArchiveFilter::Include) => None,
            _ => return Err(Error::Configuration),
        };
        if caps.list.is_none() || (archived != Some(false) && caps.archive.is_none()) {
            return Err(Error::MethodNotFound);
        }
        if caps.archive.is_none() {
            request.archived = None;
        }
        let cwd = list_root(cwd);
        request.cwd = Some(cwd.to_owned());
        let cursor = request.cursor.clone();
        let page = self
            .connection
            .send_request(request)
            .block_task()
            .await
            .map_err(classify)?;
        if page.sessions.iter().any(|s| {
            list_root(&s.cwd) != cwd
                || s.archived
                    .zip(archived)
                    .is_some_and(|(actual, want)| actual != want)
        }) {
            return Err(Error::InvalidResponse);
        }
        sessions::validate_page(
            page.sessions.iter().map(|s| s.session_id.0.as_ref()),
            page.next_cursor.as_deref(),
            cursor.as_deref(),
        )?;
        Ok(page)
    }
}

enum End {
    Close(CloseSessionRequest),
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
        self.branch(None).await
    }
    /// Fork from an explicitly advertised live cursor.
    pub async fn fork_at(&mut self, id: &str) -> Result<String, Error> {
        if !self.cursors().get(id).is_some_and(|c| c.fork) {
            return Err(Error::Configuration);
        }
        self.branch(Some(id)).await
    }
    async fn branch(&mut self, cursor: Option<&str>) -> Result<String, Error> {
        if self.session_capabilities().fork.is_none() {
            return Err(Error::MethodNotFound);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &route.stream;
        let mut request = ForkSessionRequest::new(stream.session_id().clone(), &self.cwd)
            .mcp_servers(self.backend.servers.clone());
        if let Some(id) = cursor {
            request = request.cursor_id(agent_client_protocol::v1::schema::CursorId::new(
                id.to_owned(),
            ));
        }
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
    /// Inspect advertised session status without changing the subscription.
    pub async fn status(&self) -> Result<SessionStatus, Error> {
        if self.session_capabilities().status.is_none() {
            return Err(Error::MethodNotFound);
        }
        let stream = &self.route.as_ref().ok_or(Error::SessionClosed)?.stream;
        let request = SessionStatusRequest::new(stream.session_id().clone());
        let reply = timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)?;
        Ok(reply.status)
    }

    /// Change the title and return the title actually stored by the peer.
    pub async fn set_title(&mut self, title: &str) -> Result<String, Error> {
        if self.session_capabilities().title.is_none() {
            return Err(Error::MethodNotFound);
        }
        if title.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &route.stream;
        let request = SetSessionTitleRequest::new(stream.session_id().clone(), title);
        let reply = timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)?;
        if reply.title.trim().is_empty() {
            return Err(Error::InvalidResponse);
        }
        self.route = Some(route);
        Ok(reply.title)
    }
    /// Ask the provider to release the current session without deleting it.
    pub async fn close(&mut self) -> Result<(), Error> {
        self.close_request(CloseSessionRequest::new(self.opened.id.clone()))
            .await
            .map(drop)
    }
    pub(crate) async fn close_request(
        &mut self,
        req: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, Error> {
        if req.session_id.0.as_ref() != self.opened.id {
            return Err(Error::SessionMismatch);
        }
        self.end(End::Close(req)).await
    }
    /// Explicitly archive the current session when supported.
    pub async fn archive(&mut self) -> Result<(), Error> {
        self.end(End::Archive).await.map(drop)
    }
    /// Explicitly delete the current session. This may be irreversible.
    pub async fn delete(&mut self) -> Result<(), Error> {
        self.end(End::Delete).await.map(drop)
    }
    async fn end(&mut self, action: End) -> Result<CloseSessionResponse, Error> {
        let caps = self.session_capabilities();
        let supported = match action {
            End::Close(_) => caps.close.is_some(),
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
                End::Close(req) => cx.send_request(req).block_task().await,
                End::Archive => cx
                    .send_request(ArchiveSessionRequest::new(id))
                    .block_task()
                    .await
                    .map(|_| CloseSessionResponse::new()),
                End::Delete => cx
                    .send_request(DeleteSessionRequest::new(id))
                    .block_task()
                    .await
                    .map(|_| CloseSessionResponse::new()),
            }
        })
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify);
        if sessions::refused(&result) {
            self.route = Some(route);
        }
        self.ended_by_peer = result.is_ok();
        result
    }
}
