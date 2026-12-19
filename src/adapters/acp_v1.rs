use agent_client_protocol::{
    Agent, ErrorCode,
    schema::ProtocolVersion,
    v1::{
        ActiveSession, ConnectionTo,
        schema::{
            ClientCapabilities, InitializeRequest, LoadSessionRequest, McpServer,
            NewSessionRequest, NewSessionResponse, PromptCapabilities, ResumeSessionRequest,
            SessionCapabilities, SessionConfigOption, SessionModeState,
        },
    },
};
use std::path::Path;

use crate::{
    Capabilities, Error,
    ports::{Request, SessionBackend},
};

/// Standard ACP v1 over an official Rust SDK connection.
/// Construct inside the SDK's `Client.v1().connect_with(...)` callback.
pub struct AcpV1 {
    pub(super) connection: ConnectionTo<Agent>,
    capabilities: Capabilities,
    info: agent_client_protocol::v1::schema::InitializeResponse,
    pub(super) servers: Vec<McpServer>,
    pub(super) snapshot: Option<NewSessionResponse>,
    #[cfg(feature = "runtimes")]
    initial: Option<Box<(crate::Method, NewSessionRequest)>>,
    active: Option<ActiveSession<'static, Agent>>,
}

impl AcpV1 {
    #[cfg(feature = "stdio")]
    pub(super) fn disconnected(&self) -> bool {
        self.connection.is_incoming_closed()
    }

    /// Reuse only the transport and handshake. Each session owns its own SDK stream.
    #[cfg(feature = "stdio")]
    pub(super) fn sibling(&self) -> Self {
        Self {
            connection: self.connection.clone(),
            info: self.info.clone(),
            capabilities: self.capabilities,
            servers: Vec::new(),
            snapshot: None,
            #[cfg(feature = "runtimes")]
            initial: None,
            active: None,
        }
    }

    #[cfg(feature = "runtimes")]
    pub(super) fn with_initial(
        mut self,
        initial: Option<Box<(crate::Method, NewSessionRequest)>>,
    ) -> Result<Self, Error> {
        if let Some((_, req)) = initial.as_deref() {
            let caps = self.session_capabilities();
            if (!req.additional_directories.is_empty() && caps.additional_directories.is_none())
                || (req.system_prompt.is_some() && caps.system_prompt.is_none())
                || (!req.config_options.is_empty() && caps.options.is_none())
            {
                return Err(Error::MethodNotFound);
            }
            if let Some(prompt) = &req.system_prompt {
                use agent_client_protocol::v1::schema::{ContentBlock, SystemPromptMode};
                match prompt.mode {
                    SystemPromptMode::Append => {}
                    SystemPromptMode::Override
                        if caps
                            .system_prompt
                            .as_ref()
                            .and_then(|s| s.mode.as_ref())
                            .is_some_and(|m| m.override_.is_some()) => {}
                    _ => return Err(Error::MethodNotFound),
                }
                if prompt.content.is_empty()
                    || prompt
                        .content
                        .iter()
                        .any(|b| !matches!(b, ContentBlock::Text(_)))
                {
                    return Err(Error::InvalidBlock);
                }
            }
            let mut seen = std::collections::HashSet::new();
            if req
                .config_options
                .iter()
                .any(|o| o.config_id.0.trim().is_empty() || !seen.insert(&o.config_id))
            {
                return Err(Error::Configuration);
            }
        }
        self.initial = initial;
        Ok(self)
    }

    /// Original handshake, including advertised capabilities and authentication methods.
    pub fn info(&self) -> &agent_client_protocol::v1::schema::InitializeResponse {
        &self.info
    }

    /// Session methods negotiated at initialization.
    pub fn session_capabilities(&self) -> &SessionCapabilities {
        &self.info.agent_capabilities.session_capabilities
    }

    /// Original session-mode catalog returned on the latest open.
    pub fn session_modes(&self) -> Option<&SessionModeState> {
        self.snapshot.as_ref()?.modes.as_ref()
    }

    /// Agent settings returned by the most recent open on this connection.
    pub fn config_options(&self) -> &[SessionConfigOption] {
        self.snapshot
            .as_ref()
            .and_then(|s| s.config_options.as_deref())
            .unwrap_or_default()
    }
    #[cfg(feature = "stdio")]
    pub(super) fn has_server(&self, name: &str) -> bool {
        self.servers
            .iter()
            .any(|s| super::mcp::name(s).ok() == Some(name))
    }

    /// Input types advertised by this agent during initialization.
    pub fn prompt_capabilities(&self) -> &PromptCapabilities {
        &self.info.agent_capabilities.prompt_capabilities
    }

    /// Take the session and its ordered update stream after a successful open.
    /// Opening another session replaces any previous unclaimed stream.
    pub fn take_session(&mut self) -> Option<ActiveSession<'static, Agent>> {
        self.active.take()
    }

    /// Attach trusted host descriptors to every subsequent new, resume and load request.
    /// A descriptor instructs the agent to connect. It does not prove tool availability.
    pub fn with_mcp_servers(mut self, servers: Vec<McpServer>) -> Result<Self, Error> {
        super::mcp::validate(&servers, &self.info.agent_capabilities.mcp_capabilities)?;
        self.servers = servers;
        Ok(self)
    }

    /// Initialize a fresh connection once. No host file or terminal access is advertised.
    pub async fn initialize(connection: ConnectionTo<Agent>) -> Result<Self, Error> {
        Self::initialize_with(connection, ClientCapabilities::new()).await
    }

    pub(super) async fn initialize_with(
        connection: ConnectionTo<Agent>,
        capabilities: ClientCapabilities,
    ) -> Result<Self, Error> {
        let reply = Self::handshake(&connection, capabilities).await?;
        let caps = &reply.agent_capabilities;
        Ok(Self {
            connection,
            active: None,
            servers: Vec::new(),
            snapshot: None,
            #[cfg(feature = "runtimes")]
            initial: None,
            capabilities: Capabilities {
                resume: caps.session_capabilities.resume.is_some(),
                load: caps.load_session,
            },
            info: reply,
        })
    }
    pub(super) async fn handshake(
        connection: &ConnectionTo<Agent>,
        capabilities: ClientCapabilities,
    ) -> Result<agent_client_protocol::v1::schema::InitializeResponse, Error> {
        let reply = connection
            .send_request(
                InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities),
            )
            .block_task()
            .await
            .map_err(classify)?;
        if reply.protocol_version != ProtocolVersion::V1 {
            return Err(Error::ProtocolVersion);
        }
        Ok(reply)
    }
}

impl SessionBackend for AcpV1 {
    fn capabilities(&self) -> Capabilities {
        #[cfg(feature = "runtimes")]
        if let Some((method, _)) = self.initial.as_deref() {
            // A typed resume must never silently fall back to a history load.
            return Capabilities {
                resume: self.capabilities.resume && *method == crate::Method::Resume,
                load: self.capabilities.load && *method == crate::Method::Load,
            };
        }
        self.capabilities
    }

    async fn execute(&mut self, cwd: &Path, request: Request<'_>) -> Result<String, Error> {
        // Register the SDK route before the response. In particular, load may
        // replay history before its RPC completes.
        self.active = None;
        self.snapshot = None;
        #[cfg(feature = "runtimes")]
        let initial = self
            .initial
            .take()
            .map(|v| v.1)
            .unwrap_or_else(|| NewSessionRequest::new(cwd));
        #[cfg(not(feature = "runtimes"))]
        let initial = NewSessionRequest::new(cwd);
        let cx = &self.connection;
        let servers = self.servers.clone();
        let session = match request {
            Request::New => {
                let setup = cx
                    .build_session_from(initial.mcp_servers(servers))
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.snapshot = Some(setup.response);
                setup.session
            }
            Request::Resume(id) => {
                let req = ResumeSessionRequest::new(id.to_owned(), cwd)
                    .mcp_servers(servers)
                    .additional_directories(initial.additional_directories)
                    .system_prompt(initial.system_prompt)
                    .meta(initial.meta);
                #[cfg(feature = "runtimes")]
                let req = req.config_options(initial.config_options);
                let setup = cx
                    .resume_session_from(req)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.snapshot = Some(
                    NewSessionResponse::new(setup.session.session_id().clone())
                        .modes(setup.response.modes)
                        .config_options(setup.response.config_options)
                        .meta(setup.response.meta),
                );
                setup.session
            }
            Request::Load(id) => {
                let req = LoadSessionRequest::new(id.to_owned(), cwd)
                    .mcp_servers(servers)
                    .additional_directories(initial.additional_directories)
                    .system_prompt(initial.system_prompt)
                    .meta(initial.meta);
                #[cfg(feature = "runtimes")]
                let req = req.config_options(initial.config_options);
                let setup = cx
                    .load_session_from(req)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.snapshot = Some(
                    NewSessionResponse::new(setup.session.session_id().clone())
                        .modes(setup.response.modes)
                        .config_options(setup.response.config_options)
                        .meta(setup.response.meta),
                );
                setup.session
            }
        };
        let id = session.session_id().to_string();
        self.active = Some(session);
        Ok(id)
    }
}

pub(crate) fn classify(error: agent_client_protocol::Error) -> Error {
    match error.code {
        ErrorCode::AUTH_REQUIRED => Error::AuthenticationRequired,
        ErrorCode::REQUEST_CANCELLED => Error::Cancelled,
        ErrorCode::METHOD_NOT_FOUND => Error::MethodNotFound,
        ErrorCode::RESOURCE_NOT_FOUND => Error::ResourceNotFound,
        code => Error::Rpc(code.value()),
    }
}
