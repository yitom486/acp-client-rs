//! Same-connection account reads. Native mappings expose only confirmed fields.
use super::{Backend, Error, Session, codex};
use agent_client_protocol::v1::schema::{
    AuthState, AuthStatusRequest, AuthStatusResponse, QuotaMeter, QuotaPool, QuotaPoolState,
    QuotaStatusRequest, QuotaStatusResponse,
};
use chrono::{DateTime, Datelike, SecondsFormat};

impl Session {
    /// Explicitly read the current connection's account status. ACP can include
    /// private account data. Codex reports credential presence without token refresh.
    pub async fn auth_status(
        &mut self,
        request: AuthStatusRequest,
    ) -> Result<AuthStatusResponse, Error> {
        match &mut self.0 {
            Backend::Acp(c) => {
                c.run(async move |chat| chat.auth_status(request).await)
                    .await
            }
            Backend::Codex(c) => c.auth_status_acp(request).await,
            _ => Err(Error::MethodNotFound),
        }
    }

    /// Query live quota pools. This may contact the provider. No cached fallback.
    pub async fn quota_status(
        &mut self,
        request: QuotaStatusRequest,
    ) -> Result<QuotaStatusResponse, Error> {
        match &mut self.0 {
            Backend::Acp(c) => {
                c.run(async move |chat| chat.quota_status(request).await)
                    .await
            }
            Backend::Codex(c) => c.quota_status_acp(request).await,
            _ => Err(Error::MethodNotFound),
        }
    }
}

impl codex::Conversation {
    pub(crate) async fn auth_status_acp(
        &mut self,
        request: AuthStatusRequest,
    ) -> Result<AuthStatusResponse, Error> {
        if request.meta.is_some() {
            return Err(Error::Configuration);
        }
        let account = self.account().await?;
        let state = if account.kind.is_some() {
            AuthState::Authenticated
        } else if account.requires_openai_auth {
            AuthState::Unauthenticated
        } else {
            // A custom provider may still require its own credentials.
            AuthState::Unknown
        };
        Ok(AuthStatusResponse::new(state))
    }
    pub(crate) async fn quota_status_acp(
        &mut self,
        request: QuotaStatusRequest,
    ) -> Result<QuotaStatusResponse, Error> {
        if request.meta.is_some() {
            return Err(Error::Configuration);
        }
        let data = self.rate_limits().await?;
        let pools = match data.rate_limits_by_limit_id {
            Some(map) if !map.is_empty() => map
                .into_iter()
                .map(|(id, b)| pool(id, b))
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                let id = data
                    .rate_limits
                    .limit_id
                    .clone()
                    .unwrap_or_else(|| "default".into());
                vec![pool(id, data.rate_limits)?]
            }
        };
        Ok(QuotaStatusResponse::new(pools))
    }
}

fn pool(id: String, bucket: codex::RateBucket) -> Result<QuotaPool, Error> {
    if id.trim().is_empty() || bucket.limit_id.as_ref().is_some_and(|given| given != &id) {
        return Err(Error::InvalidResponse);
    }
    let mut meters = Vec::new();
    for (name, window) in [("primary", bucket.primary), ("secondary", bucket.secondary)] {
        let Some(w) = window else { continue };
        if w.used_percent < 0 || w.window_duration_mins.is_some_and(|m| m <= 0) {
            return Err(Error::InvalidResponse);
        }
        let mut meter = QuotaMeter::new(name).used_percent(f64::from(w.used_percent));
        if let Some(minutes) = w.window_duration_mins {
            meter = meter.window(format!("PT{minutes}M"));
        }
        if let Some(seconds) = w.resets_at {
            let instant = DateTime::from_timestamp(seconds, 0).ok_or(Error::InvalidResponse)?;
            if !(0..=9999).contains(&instant.year()) {
                return Err(Error::InvalidResponse);
            }
            meter = meter.resets_at(instant.to_rfc3339_opts(SecondsFormat::Secs, true));
        }
        meters.push(meter);
    }
    let mut pool = QuotaPool::new(id, meters);
    if bucket.spend_control_reached == Some(true) {
        pool = pool.state(QuotaPoolState::Unavailable);
    }
    Ok(pool)
}
