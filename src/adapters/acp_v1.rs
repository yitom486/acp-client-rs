use agent_client_protocol::{
    Agent, ErrorCode,
    schema::ProtocolVersion,
    v1::{
        ActiveSession, ConnectionTo,
        schema::{
            ClientCapabilities, InitializeRequest, LoadSessionRequest, McpCapabilities, McpServer,
            NewSessionRequest, PromptCapabilities, ResumeSessionRequest, SessionCapabilities,
            SessionConfigOption, SessionModeState,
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
    connection: ConnectionTo<Agent>,
    capabilities: Capabilities,
    mcp_caps: McpCapabilities,
    prompt_caps: PromptCapabilities,
    pub(super) servers: Vec<McpServer>,
    session_caps: SessionCapabilities,
    options: Vec<SessionConfigOption>,
    modes: Option<SessionModeState>,
    active: Option<ActiveSession<'static, Agent>>,
}

impl AcpV1 {
    /// Session methods negotiated at initialization.
    pub fn session_capabilities(&self) -> &SessionCapabilities {
        &self.session_caps
    }

    /// Original session-mode catalog returned on the latest open.
    pub fn session_modes(&self) -> Option<&SessionModeState> {
        self.modes.as_ref()
    }

    /// Agent settings returned by the most recent open on this connection.
    pub fn config_options(&self) -> &[SessionConfigOption] {
        &self.options
    }
    #[cfg(feature = "stdio")]
    pub(super) fn has_server(&self, name: &str) -> bool {
        self.servers
            .iter()
            .any(|s| super::mcp::name(s).ok() == Some(name))
    }

    /// Input types advertised by this agent during initialization.
    pub fn prompt_capabilities(&self) -> &PromptCapabilities {
        &self.prompt_caps
    }

    /// Take the session and its ordered update stream after a successful open.
    /// Opening another session replaces any previous unclaimed stream.
    pub fn take_session(&mut self) -> Option<ActiveSession<'static, Agent>> {
        self.active.take()
    }

    /// Attach trusted host descriptors to every subsequent new, resume and load request.
    /// A descriptor instructs the agent to connect. It does not prove tool availability.
    pub fn with_mcp_servers(mut self, servers: Vec<McpServer>) -> Result<Self, Error> {
        super::mcp::validate(&servers, &self.mcp_caps)?;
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
        let caps = reply.agent_capabilities;
        Ok(Self {
            connection,
            active: None,
            mcp_caps: caps.mcp_capabilities,
            prompt_caps: caps.prompt_capabilities,
            servers: Vec::new(),
            options: Vec::new(),
            modes: None,
            capabilities: Capabilities {
                resume: caps.session_capabilities.resume.is_some(),
                load: caps.load_session,
            },
            session_caps: caps.session_capabilities,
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
        self.capabilities
    }

    async fn execute(&mut self, cwd: &Path, request: Request<'_>) -> Result<String, Error> {
        // Register the SDK route before the response. In particular, load may
        // replay history before its RPC completes.
        self.active = None;
        self.options.clear();
        self.modes = None;
        let cx = &self.connection;
        let servers = self.servers.clone();
        let session = match request {
            Request::New => {
                let setup = cx
                    .build_session_from(NewSessionRequest::new(cwd).mcp_servers(servers))
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.modes = setup.response.modes;
                self.options = setup.response.config_options.unwrap_or_default();
                setup.session
            }
            Request::Resume(id) => {
                let setup = cx
                    .resume_session_from(
                        ResumeSessionRequest::new(id.to_owned(), cwd).mcp_servers(servers),
                    )
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.modes = setup.response.modes;
                self.options = setup.response.config_options.unwrap_or_default();
                setup.session
            }
            Request::Load(id) => {
                let setup = cx
                    .load_session_from(
                        LoadSessionRequest::new(id.to_owned(), cwd).mcp_servers(servers),
                    )
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?;
                self.modes = setup.response.modes;
                self.options = setup.response.config_options.unwrap_or_default();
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
