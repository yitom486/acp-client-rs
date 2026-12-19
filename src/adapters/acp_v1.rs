use agent_client_protocol::{
    Agent, ErrorCode,
    schema::ProtocolVersion,
    v1::{ActiveSession, ConnectionTo, schema::InitializeRequest},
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
    active: Option<ActiveSession<'static, Agent>>,
}

impl AcpV1 {
    /// Take the session and its ordered update stream after a successful open.
    /// Opening another session replaces any previous unclaimed stream.
    pub fn take_session(&mut self) -> Option<ActiveSession<'static, Agent>> {
        self.active.take()
    }

    /// Initialize a fresh connection once. No host file or terminal access is advertised.
    pub async fn initialize(connection: ConnectionTo<Agent>) -> Result<Self, Error> {
        let reply = connection
            .send_request(InitializeRequest::new(ProtocolVersion::V1))
            .block_task()
            .await
            .map_err(classify)?;
        if reply.protocol_version != ProtocolVersion::V1 {
            return Err(Error::ProtocolVersion);
        }
        let caps = reply.agent_capabilities;
        Ok(Self {
            connection,
            active: None,
            capabilities: Capabilities {
                resume: caps.session_capabilities.resume.is_some(),
                load: caps.load_session,
            },
        })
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
        let cx = &self.connection;
        let session = match request {
            Request::New => {
                cx.build_session(cwd)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?
                    .session
            }
            Request::Resume(id) => {
                cx.resume_session(id.to_owned(), cwd)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?
                    .session
            }
            Request::Load(id) => {
                cx.load_session(id.to_owned(), cwd)
                    .block_task()
                    .start_session()
                    .await
                    .map_err(classify)?
                    .session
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
