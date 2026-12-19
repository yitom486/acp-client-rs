use agent_client_protocol::{
    Agent, ErrorCode,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{InitializeRequest, LoadSessionRequest, NewSessionRequest, ResumeSessionRequest},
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
}

impl AcpV1 {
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
        // ACP v1 only returns an ID for session/new. A successful restore
        // acknowledges the existing ID from the request.
        match request {
            Request::New => {
                let reply = self
                    .connection
                    .send_request(NewSessionRequest::new(cwd))
                    .block_task()
                    .await
                    .map_err(classify)?;
                Ok(reply.session_id.to_string())
            }
            Request::Resume(id) => {
                self.connection
                    .send_request(ResumeSessionRequest::new(id.to_owned(), cwd))
                    .block_task()
                    .await
                    .map_err(classify)?;
                Ok(id.to_owned())
            }
            Request::Load(id) => {
                self.connection
                    .send_request(LoadSessionRequest::new(id.to_owned(), cwd))
                    .block_task()
                    .await
                    .map_err(classify)?;
                Ok(id.to_owned())
            }
        }
    }
}

fn classify(error: agent_client_protocol::Error) -> Error {
    match error.code {
        ErrorCode::AUTH_REQUIRED => Error::AuthenticationRequired,
        ErrorCode::REQUEST_CANCELLED => Error::Cancelled,
        ErrorCode::METHOD_NOT_FOUND => Error::MethodNotFound,
        ErrorCode::RESOURCE_NOT_FOUND => Error::ResourceNotFound,
        code => Error::Rpc(code.value()),
    }
}
