//! ACP-shaped operations over a single, explicitly selected runtime and workspace.
use super::{
    AgentCapabilities, CancelNotification, CloseSessionRequest, CloseSessionResponse, Controls,
    Launch, ListSessionsRequest, ListSessionsResponse, LoadSessionRequest, LoadSessionResponse,
    NativeTools, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, Protocol,
    ResumeSessionRequest, ResumeSessionResponse, SessionArchiveFilter, SessionCapabilities,
    SessionId, SessionInfo, SessionNotification, StopReason, native, session::codex_response,
};
use crate::{
    Error, Method, OpenMode,
    adapters::{
        codex,
        events::{ChildSession, Subscription},
        stdio,
    },
};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

#[path = "dynamic.rs"]
mod dynamic;
#[path = "group_turns.rs"]
mod turns;
pub use dynamic::SessionState;
pub use turns::Cancellation;
#[derive(Clone, Default)]
struct Sink {
    update: Option<Arc<dyn Fn(SessionNotification) + Send + Sync>>,
    native: Option<(Protocol, super::native_event::Handler)>,
}
impl Sink {
    fn install(&self, id: &SessionId, events: &mut crate::adapters::events::Events) {
        if let Some(send) = self.update.clone() {
            events.on_update(id.to_string(), move |update| send(update));
        }
        events.observer = self
            .native
            .as_ref()
            .map(|(protocol, send)| super::NativeSink {
                session: id.to_string(),
                protocol: *protocol,
                send: send.clone(),
            });
    }
}
type Factory<T> = Box<dyn FnMut() -> T + Send + Sync>;

enum Sessions {
    Acp(Option<Box<stdio::SessionGroup>>),
    Codex(Option<Box<codex::ThreadGroup>>),
    Native(Vec<native::Chat>),
}

/// A group is bound to one runtime, user and workspace. Native ACP and Codex
/// share a transport. Claude and Pi isolate each session in a separate process.
/// A group does not imply host or filesystem isolation between sessions.
#[must_use = "await disconnect to release all processes"]
pub struct SessionGroup<'a> {
    launch: Launch<'a>,
    cwd: PathBuf,
    sessions: Sessions,
    sink: Sink,
    cancel: Cancellation,
    busy: HashMap<SessionId, dynamic::Slot>,
    acp: Option<Factory<(stdio::SessionOptions, stdio::ClientServices)>>,
    codex: Option<Factory<codex::Config>>,
    tools: Option<Factory<NativeTools>>,
}

impl<'a> Launch<'a> {
    /// Prepare a group without spawning a process. Use a trusted executable and
    /// an agent that supports multiple sessions when sharing an ACP connection.
    pub fn sessions(self, cwd: &Path) -> Result<SessionGroup<'a>, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        if !self.program.is_absolute() {
            return Err(Error::Configuration);
        }
        let sessions = match self.runtime.protocol {
            Protocol::Acp => Sessions::Acp(None),
            Protocol::Codex => Sessions::Codex(None),
            Protocol::Claude | Protocol::Pi => Sessions::Native(Vec::new()),
        };
        Ok(SessionGroup {
            launch: self,
            cwd: cwd.into(),
            sessions,
            sink: Sink::default(),
            cancel: Cancellation::default(),
            busy: HashMap::new(),
            acp: None,
            codex: None,
            tools: None,
        })
    }
}

impl SessionGroup<'_> {
    /// The exact working directory accepted for session creation and recovery.
    pub fn workspace(&self) -> &Path {
        &self.cwd
    }

    /// Supply fresh host handlers and limits for each ACP session. MCP descriptors
    /// come from the SDK request. The first session fixes advertised capabilities.
    pub fn with_acp_services(
        mut self,
        f: impl FnMut() -> (stdio::SessionOptions, stdio::ClientServices) + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if !matches!(self.sessions, Sessions::Acp(None)) {
            return Err(Error::Configuration);
        }
        self.acp = Some(Box::new(f));
        Ok(self)
    }
    /// Provide per-thread sandbox, approvals and limits. The launch path stays fixed.
    pub fn with_codex_config(
        mut self,
        f: impl FnMut() -> codex::Config + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if !matches!(self.sessions, Sessions::Codex(None)) {
            return Err(Error::Configuration);
        }
        self.codex = Some(Box::new(f));
        Ok(self)
    }
    /// Explicitly enable tools for Claude or Pi sessions.
    pub fn with_native_tools(
        mut self,
        f: impl FnMut() -> NativeTools + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        if !self.busy.is_empty()
            || !matches!(&self.sessions,Sessions::Native(chats) if chats.is_empty())
        {
            return Err(Error::Configuration);
        }
        self.tools = Some(Box::new(f));
        Ok(self)
    }

    /// Create one session. Unsupported request fields are rejected before sending.
    pub async fn new_session(
        &mut self,
        req: NewSessionRequest,
    ) -> Result<NewSessionResponse, Error> {
        self.attach(req, None, Method::New).await
    }

    /// Strict resume without substituting load or creating a new session.
    pub async fn resume_session(
        &mut self,
        req: ResumeSessionRequest,
    ) -> Result<ResumeSessionResponse, Error> {
        let init = NewSessionRequest::new(req.cwd)
            .mcp_servers(req.mcp_servers)
            .additional_directories(req.additional_directories)
            .system_prompt(req.system_prompt)
            .config_options(req.config_options)
            .meta(req.meta);
        let r = self
            .attach(init, Some(req.session_id), Method::Resume)
            .await?;
        Ok(ResumeSessionResponse::new()
            .config_options(r.config_options)
            .modes(r.modes)
            .meta(r.meta))
    }
    /// Perform ACP session/load only. Historical replay stays out of live answers.
    pub async fn load_session(
        &mut self,
        req: LoadSessionRequest,
    ) -> Result<LoadSessionResponse, Error> {
        let init = NewSessionRequest::new(req.cwd)
            .mcp_servers(req.mcp_servers)
            .additional_directories(req.additional_directories)
            .system_prompt(req.system_prompt)
            .config_options(req.config_options)
            .meta(req.meta);
        let r = self
            .attach(init, Some(req.session_id), Method::Load)
            .await?;
        Ok(LoadSessionResponse::new()
            .config_options(r.config_options)
            .modes(r.modes)
            .meta(r.meta))
    }

    async fn attach(
        &mut self,
        mut req: NewSessionRequest,
        id: Option<SessionId>,
        method: Method,
    ) -> Result<NewSessionResponse, Error> {
        self.collect_turns();
        if !req.cwd.is_absolute() || req.additional_directories.iter().any(|p| !p.is_absolute()) {
            return Err(Error::RelativeDirectory);
        }
        if req.cwd != self.cwd {
            return Err(Error::Configuration);
        }
        let mode = if let Some(id) = &id {
            let key = id.0.as_ref();
            if key.trim().is_empty() {
                return Err(Error::EmptySessionId);
            }
            if key.trim() != key {
                return Err(Error::SessionMismatch);
            }
            if self.session_ids().contains(id) {
                return Err(Error::SessionAlreadyOpen);
            }
            OpenMode::RestoreOnly(key)
        } else {
            OpenMode::New
        };
        if !matches!(self.sessions, Sessions::Acp(_)) {
            if method == Method::Load {
                return Err(Error::MethodNotFound);
            }
            if req.system_prompt.is_some()
                || !req.additional_directories.is_empty()
                || !req.config_options.is_empty()
                || req.meta.is_some()
            {
                return Err(Error::Configuration);
            }
        }
        let mut launch = Launch::new(self.launch.runtime, self.launch.program);
        launch.limits = self.launch.limits;
        match &mut self.sessions {
            Sessions::Acp(slot) => {
                let (mut options, mut services) = self
                    .acp
                    .as_mut()
                    .map(|f| f())
                    .unwrap_or_else(|| (launch.limits.into(), Default::default()));
                if !options.mcp_servers.is_empty() {
                    return Err(Error::Configuration);
                }
                options.mcp_servers = std::mem::take(&mut req.mcp_servers);
                services.initial = Some(Box::new((method, req)));
                let opened = if let Some(group) = slot {
                    group.open_with_services(mode, options, services).await?
                } else {
                    let connection = launch
                        .connect_acp(&self.cwd, mode, options, None, services)
                        .await?;
                    let opened = connection.opened().clone();
                    *slot = Some(Box::new(connection.into_sessions()));
                    opened
                };
                slot.as_ref()
                    .ok_or(Error::SessionClosed)?
                    .conversation(&opened.id)?
                    .open_snapshot()
                    .cloned()
                    .ok_or(Error::InvalidResponse)
            }
            Sessions::Codex(slot) => {
                let mut config = self.codex.as_mut().map(|f| f()).unwrap_or_else(|| {
                    let mut config = codex::Config::default();
                    config.limits = launch.limits;
                    config
                });
                config.program = launch.program.into();
                if !config.mcp_servers.is_empty() {
                    return Err(Error::Configuration);
                }
                config.mcp_servers = req.mcp_servers;
                let opened = if let Some(group) = slot {
                    group.open(config, mode).await?
                } else {
                    let chat = launch.connect_codex(&self.cwd, mode, config).await?;
                    let opened = chat.opened().clone();
                    *slot = Some(Box::new(chat.into_threads()?));
                    opened
                };
                Ok(NewSessionResponse::new(opened.id))
            }
            Sessions::Native(chats) => {
                let mut tools = self.tools.as_mut().map(|f| f()).unwrap_or_default();
                if !tools.claude_servers.is_empty() {
                    return Err(Error::Configuration);
                }
                if !req.mcp_servers.is_empty() {
                    if launch.runtime.protocol != Protocol::Claude {
                        return Err(Error::UnsupportedMcp);
                    }
                    tools = tools.with_claude_mcp_servers(req.mcp_servers)?;
                }
                let chat = native::Chat::open(launch, &self.cwd, mode, tools, None).await?;
                if chats.iter().any(|c| c.opened.id == chat.opened.id)
                    || self
                        .busy
                        .contains_key(&SessionId::new(chat.opened.id.clone()))
                {
                    let _ = chat.disconnect().await;
                    return Err(Error::SessionMismatch);
                }
                let reply = NewSessionResponse::new(chat.opened.id.clone());
                chats.push(chat);
                Ok(reply)
            }
        }
    }

    /// ACP handshake, or a conservative SDK capability projection for native CLIs.
    /// ACP capabilities are unknown until the first session has been opened.
    pub fn agent_capabilities(&self) -> Option<AgentCapabilities> {
        use agent_client_protocol::v1::schema::{
            McpCapabilities, PromptCapabilities, SessionCloseCapabilities, SessionListCapabilities,
            SessionResumeCapabilities,
        };
        let resume = SessionCapabilities::new().resume(SessionResumeCapabilities::new());
        match &self.sessions {
            Sessions::Acp(group) => group.as_ref().map(|g| g.agent_capabilities().clone()),
            Sessions::Codex(_) => Some(
                AgentCapabilities::new()
                    .session_capabilities(
                        resume
                            .list(SessionListCapabilities::new())
                            .close(SessionCloseCapabilities::new()),
                    )
                    .mcp_capabilities(McpCapabilities::new().http(true)),
            ),
            Sessions::Native(_) => Some(
                AgentCapabilities::new()
                    .session_capabilities(resume)
                    .prompt_capabilities(PromptCapabilities::new().image(true)),
            ),
        }
    }

    /// One page of persisted sessions, restricted to this workspace. Before the
    /// first session, use a temporary connection without creating a conversation.
    pub async fn list_sessions(
        &mut self,
        req: ListSessionsRequest,
    ) -> Result<ListSessionsResponse, Error> {
        if req.cwd.as_ref().is_some_and(|cwd| cwd != &self.cwd) {
            return Err(Error::Configuration);
        }
        crate::adapters::sessions::validate(&self.cwd, req.cursor.as_deref())?;
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => g.list_page(req, self.launch.limits).await,
            Sessions::Acp(None) => {
                stdio::list_page(
                    self.launch.runtime.acp_config(self.launch.program)?,
                    &self.cwd,
                    req,
                    self.launch.limits,
                )
                .await
            }
            Sessions::Codex(slot) => {
                if req.meta.is_some() {
                    return Err(Error::Configuration);
                }
                let archived = match req.archived {
                    None | Some(SessionArchiveFilter::Exclude) => false,
                    Some(SessionArchiveFilter::Only) => true,
                    _ => return Err(Error::MethodNotFound),
                };
                let cursor = req.cursor.as_deref();
                let page = if let Some(group) = slot {
                    group
                        .list_page(archived, cursor, self.launch.limits)
                        .await?
                } else {
                    self.launch
                        .list_sessions(&self.cwd, archived, cursor)
                        .await?
                };
                let items = page
                    .sessions
                    .into_iter()
                    .map(|s| {
                        SessionInfo::new(s.id, self.cwd.clone())
                            .title(s.title)
                            .archived(archived)
                    })
                    .collect();
                Ok(ListSessionsResponse::new(items).next_cursor(page.next_cursor))
            }
            Sessions::Native(_) => Err(Error::MethodNotFound),
        }
    }

    /// Attached IDs, including failed sessions not yet released. This is local
    /// inventory, independent of the provider's persisted session/list pages.
    pub fn session_ids(&self) -> Vec<SessionId> {
        let to_id = |opened: &crate::OpenedSession| SessionId::new(opened.id.clone());
        let mut ids: Vec<_> = match &self.sessions {
            Sessions::Acp(Some(g)) => g.sessions().map(to_id).collect(),
            Sessions::Codex(Some(g)) => g.threads().map(to_id).collect(),
            Sessions::Native(v) => v.iter().map(|c| to_id(&c.opened)).collect(),
            _ => vec![],
        };
        ids.extend(self.busy.keys().cloned());
        ids
    }
    /// Per-session lifecycle support from the underlying runtime.
    pub fn controls(&self, id: &SessionId) -> Result<Controls, Error> {
        if let Some(slot) = self.busy.get(id) {
            return Ok(slot.controls);
        }
        let key = id.0.as_ref();
        match &self.sessions {
            Sessions::Acp(Some(g)) => Ok(Controls::acp(g.conversation(key)?)),
            Sessions::Codex(Some(g)) => g.conversation(key).map(|_| Controls::codex()),
            Sessions::Native(v) => Ok(Controls::native(&v[index(v, key)?])),
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Query account status on the selected session's connection. Requires an attached session.
    pub async fn auth_status(
        &mut self,
        id: &SessionId,
        request: super::AuthStatusRequest,
    ) -> Result<super::AuthStatusResponse, Error> {
        self.idle(id)?;
        let key = id.0.as_ref();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => {
                g.run(key, async move |c| c.auth_status(request).await)
                    .await
            }
            Sessions::Codex(Some(g)) => {
                g.run(key, async move |c| c.auth_status_acp(request).await)
                    .await
            }
            Sessions::Native(chats) => {
                index(chats, key)?;
                Err(Error::MethodNotFound)
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Query quota for the selected thread's provider. Requires an attached session.
    pub async fn quota_status(
        &mut self,
        id: &SessionId,
        request: super::QuotaStatusRequest,
    ) -> Result<super::QuotaStatusResponse, Error> {
        self.idle(id)?;
        let key = id.0.as_ref();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => {
                g.run(key, async move |c| c.quota_status(request).await)
                    .await
            }
            Sessions::Codex(Some(g)) => {
                g.run(key, async move |c| c.quota_status_acp(request).await)
                    .await
            }
            Sessions::Native(chats) => {
                index(chats, key)?;
                Err(Error::MethodNotFound)
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Subscribe to one session's bounded activity stream.
    pub fn subscribe(&self, id: &SessionId) -> Result<Subscription, Error> {
        if let Some(slot) = self.busy.get(id) {
            return Ok(slot.events.subscribe());
        }
        let key = id.0.as_ref();
        match &self.sessions {
            Sessions::Acp(Some(g)) => Ok(g.conversation(key)?.subscribe()),
            Sessions::Codex(Some(g)) => Ok(g.conversation(key)?.subscribe()),
            Sessions::Native(v) => Ok(v[index(v, key)?].events.subscribe()),
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Latest observed children belonging to this session.
    pub fn children(&self, id: &SessionId) -> Result<Vec<ChildSession>, Error> {
        if let Some(slot) = self.busy.get(id) {
            return Ok(slot.events.children());
        }
        let key = id.0.as_ref();
        match &self.sessions {
            Sessions::Acp(Some(g)) => Ok(g.conversation(key)?.children()),
            Sessions::Codex(Some(g)) => Ok(g.conversation(key)?.children()),
            Sessions::Native(v) => Ok(v[index(v, key)?].events.children()),
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Last 256 observed Claude tasks on an idle or busy route.
    pub fn tasks(
        &self,
        id: &SessionId,
    ) -> Result<Vec<crate::adapters::events::TaskActivity>, Error> {
        if let Some(slot) = self.busy.get(id) {
            return Ok(slot.events.tasks());
        }
        if let Sessions::Native(chats) = &self.sessions {
            return Ok(chats[index(chats, id.0.as_ref())?].events.tasks());
        }
        self.controls(id)?;
        Ok(Vec::new())
    }
    /// Request protocol close and detach after confirmation. Codex unsubscribes.
    /// Claude and Pi only offer local release, so return MethodNotFound.
    pub async fn close_session(
        &mut self,
        req: CloseSessionRequest,
    ) -> Result<CloseSessionResponse, Error> {
        self.idle(&req.session_id)?;
        let key = req.session_id.to_string();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => {
                let response = g
                    .run(&key, async move |chat| chat.close_request(req).await)
                    .await?;
                g.release(&key)?;
                Ok(response)
            }
            Sessions::Codex(Some(g)) => {
                if req.meta.is_some() {
                    return Err(Error::Configuration);
                }
                g.conversation(&key)?;
                g.release(&key).await?;
                Ok(CloseSessionResponse::new())
            }
            Sessions::Native(v) => {
                index(v, &key)?;
                Err(Error::MethodNotFound)
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Release a local route without erasing history. Codex unsubscribes live threads.
    /// This also shuts down the per-session Claude or Pi subprocess.
    pub async fn release(&mut self, id: &SessionId) -> Result<(), Error> {
        self.idle(id)?;
        let key = id.0.as_ref();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => g.release(key),
            Sessions::Codex(Some(g)) => g.release(key).await,
            Sessions::Native(v) => {
                let i = index(v, key)?;
                v.swap_remove(i).disconnect().await
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Stop the group's transports, including after a failed operation. For
    /// graceful shutdown call cancel_active and drain the caller-owned futures
    /// first. This method cannot poll them or confirm their cancellation.
    pub async fn disconnect(mut self) -> Result<(), Error> {
        self.collect_turns();
        self.busy.clear();
        match self.sessions {
            Sessions::Acp(Some(g)) => g.disconnect().await,
            Sessions::Codex(Some(g)) => g.disconnect().await,
            Sessions::Native(v) => {
                let mut result = Ok(());
                for chat in v {
                    result = result.and(chat.disconnect().await);
                }
                result
            }
            _ => Ok(()),
        }
    }
}

fn index(v: &[native::Chat], key: &str) -> Result<usize, Error> {
    v.iter()
        .position(|c| c.opened.id == key)
        .ok_or(Error::ResourceNotFound)
}
