//! Explicit ACP connection-level operations. Never start an interactive login automatically.
use super::{AcpAgentConfig, AcpV1, Limits};
use crate::{Error, adapters::acp_v1::classify};
use agent_client_protocol::{
    AcpAgent, Agent, Client,
    v1::{ConnectionTo, schema::*},
};
use std::path::Path;
use tokio::time::timeout;

async fn inspect<T>(
    agent: AcpAgentConfig,
    limits: Limits,
    run: impl AsyncFnOnce(ConnectionTo<Agent>, InitializeResponse) -> Result<T, Error> + Send,
) -> Result<T, Error>
where
    T: Send,
{
    Client
        .v1()
        .connect_with(AcpAgent::new(agent), async move |cx| {
            Ok(timeout(limits.setup, async {
                let info = AcpV1::handshake(&cx, ClientCapabilities::new()).await?;
                run(cx, info).await
            })
            .await
            .unwrap_or(Err(Error::TimedOut)))
        })
        .await
        .map_err(|_| Error::Disconnected)?
}

/// Query advertised account state. The returned accounts can contain personal data.
pub async fn auth_status(
    agent: AcpAgentConfig,
    limits: Limits,
) -> Result<AuthStatusResponse, Error> {
    inspect(agent, limits, async |cx, info| {
        if info.agent_capabilities.auth.status.is_none() {
            return Err(Error::MethodNotFound);
        }
        cx.send_request(AuthStatusRequest::new())
            .block_task()
            .await
            .map_err(classify)
    })
    .await
}

/// Invoke exactly one advertised agent-managed method. Terminal login belongs to the host.
/// Use Connection::open_authenticated for authentication bound to the current connection.
pub async fn authenticate(
    agent: AcpAgentConfig,
    method: &str,
    limits: Limits,
) -> Result<(), Error> {
    inspect(agent, limits, async |cx, info| {
        authenticate_on(&cx, &info, method).await
    })
    .await
}

pub(super) async fn authenticate_on(
    cx: &ConnectionTo<Agent>,
    info: &InitializeResponse,
    method: &str,
) -> Result<(), Error> {
    let mut methods = info
        .auth_methods
        .iter()
        .filter(|m| m.id().0.as_ref() == method);
    if method.trim().is_empty()
        || !matches!(methods.next(), Some(AuthMethod::Agent(_)))
        || methods.next().is_some()
    {
        return Err(Error::Configuration);
    }
    cx.send_request(AuthenticateRequest::new(method.to_owned()))
        .block_task()
        .await
        .map_err(classify)?;
    Ok(())
}

/// Explicitly request logout. May affect other connections using the same CLI account.
pub async fn logout(agent: AcpAgentConfig, limits: Limits) -> Result<(), Error> {
    inspect(agent, limits, async |cx, info| {
        if info.agent_capabilities.auth.logout.is_none() {
            return Err(Error::MethodNotFound);
        }
        cx.send_request(LogoutRequest::new())
            .block_task()
            .await
            .map_err(classify)?;
        Ok(())
    })
    .await
}

/// Query the agent's quota pools without opening a session.
pub async fn quota_status(
    agent: AcpAgentConfig,
    limits: Limits,
) -> Result<QuotaStatusResponse, Error> {
    inspect(agent, limits, async |cx, info| {
        if info.agent_capabilities.quota.is_none() {
            return Err(Error::MethodNotFound);
        }
        cx.send_request(QuotaStatusRequest::new())
            .block_task()
            .await
            .map_err(classify)
    })
    .await
}

/// Inspect pre-session settings in a host-approved workspace.
pub async fn session_options(
    agent: AcpAgentConfig,
    cwd: &Path,
    limits: Limits,
) -> Result<SessionOptionsResponse, Error> {
    if !cwd.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    inspect(agent, limits, async |cx, info| {
        if info
            .agent_capabilities
            .session_capabilities
            .options
            .is_none()
        {
            return Err(Error::MethodNotFound);
        }
        cx.send_request(SessionOptionsRequest::new(cwd))
            .block_task()
            .await
            .map_err(classify)
    })
    .await
}

/// Unarchive one explicitly authorized ID without implicitly opening a new session.
pub async fn unarchive(agent: AcpAgentConfig, id: &str, limits: Limits) -> Result<(), Error> {
    if id.trim().is_empty() {
        return Err(Error::EmptySessionId);
    }
    inspect(agent, limits, async |cx, info| {
        if info
            .agent_capabilities
            .session_capabilities
            .archive
            .is_none()
        {
            return Err(Error::MethodNotFound);
        }
        cx.send_request(UnarchiveSessionRequest::new(id.to_owned()))
            .block_task()
            .await
            .map_err(classify)?;
        Ok(())
    })
    .await
}

/// List configurable providers without starting a session.
pub async fn list_providers(
    agent: AcpAgentConfig,
    limits: Limits,
) -> Result<Vec<ProviderInfo>, Error> {
    inspect(agent, limits, async |cx, info| providers(&cx, &info).await).await
}
pub(super) async fn providers(
    cx: &ConnectionTo<Agent>,
    info: &InitializeResponse,
) -> Result<Vec<ProviderInfo>, Error> {
    if info.agent_capabilities.providers.is_none() {
        return Err(Error::MethodNotFound);
    }
    Ok(cx
        .send_request(ListProvidersRequest::new())
        .block_task()
        .await
        .map_err(classify)?
        .providers)
}

impl super::Conversation {
    /// Read the current connection's auth state. May include private account details.
    pub async fn auth_status(
        &self,
        request: AuthStatusRequest,
    ) -> Result<AuthStatusResponse, Error> {
        let stream = &self.route.as_ref().ok_or(Error::SessionClosed)?.stream;
        if self.info().agent_capabilities.auth.status.is_none() {
            return Err(Error::MethodNotFound);
        }
        timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)
    }
    /// Query current quota pools without creating a new process or replacing pushed snapshots.
    pub async fn quota_status(
        &self,
        request: QuotaStatusRequest,
    ) -> Result<QuotaStatusResponse, Error> {
        let stream = &self.route.as_ref().ok_or(Error::SessionClosed)?.stream;
        if self.info().agent_capabilities.quota.is_none() {
            return Err(Error::MethodNotFound);
        }
        timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)
    }
}
