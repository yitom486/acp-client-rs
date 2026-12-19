use super::{Config, Conversation, Wire, initialize, string};
use crate::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};
use tokio::time::timeout;

/// Public account metadata. No email, workspace name, ID or authentication material.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Whether the default provider requires OpenAI credentials.
    pub requires_openai_auth: bool,
    /// Server-reported account type, if present. This does not verify external credentials.
    pub kind: Option<String>,
    /// Subscription tier where reported.
    pub plan: Option<String>,
}
fn account(value: Value) -> Result<Account, Error> {
    let requires_openai_auth = value["requiresOpenaiAuth"]
        .as_bool()
        .ok_or(Error::InvalidResponse)?;
    let (kind, plan) = match &value["account"] {
        Value::Null => (None, None),
        a => {
            let plan = match &a["planType"] {
                Value::Null => None,
                p => Some(string(p)?.to_owned()),
            };
            (Some(string(&a["type"])?.to_owned()), plan)
        }
    };
    Ok(Account {
        requires_openai_auth,
        kind,
        plan,
    })
}

/// Usage over a server-defined window. Missing fields are unknown.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RateWindow {
    /// Consumed percentage as reported by the provider, without clamping.
    pub used_percent: i32,
    /// Length of the accounting window in minutes.
    pub window_duration_mins: Option<i64>,
    /// Reset timestamp in Unix seconds.
    pub resets_at: Option<i64>,
}

/// One metered bucket, independent of conversation token usage.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RateBucket {
    /// Identifier supplied by the provider.
    pub limit_id: Option<String>,
    /// Primary usage window when available.
    pub primary: Option<RateWindow>,
    /// Additional window when available.
    pub secondary: Option<RateWindow>,
    /// Explicit provider spend-control signal.
    pub spend_control_reached: Option<bool>,
}

/// Complete set of rate-limit windows from one explicit read.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RateLimits {
    /// Compatibility view. Do not add this to the individual buckets.
    pub rate_limits: RateBucket,
    /// Distinct buckets indexed by provider limit ID, if supported.
    pub rate_limits_by_limit_id: Option<BTreeMap<String, RateBucket>>,
}

/// A successful App Server handshake, without opening a thread.
pub struct RuntimeInfo {
    /// Opaque identity reported by this server, not a guaranteed semantic version.
    pub user_agent: String,
    /// Default account status without requesting token refresh.
    pub account: Account,
}

pub(super) async fn inspect<T>(
    config: &Config,
    cwd: &Path,
    read: impl AsyncFnOnce(&mut Wire, String) -> Result<T, Error>,
) -> Result<T, Error> {
    if !cwd.is_absolute() {
        return Err(Error::RelativeDirectory);
    }
    let mut wire = Wire::spawn(&config.program, cwd)?;
    let result = timeout(config.limits.setup, async {
        let identity = initialize(&mut wire, config).await?;
        read(&mut wire, identity).await
    })
    .await
    .map_err(|_| Error::TimedOut);
    let closed = wire.close().await;
    let value = result??;
    closed?;
    Ok(value)
}
fn account_request() -> Value {
    json!({"refreshToken":false})
}

/// Inspect a trusted Codex executable and its default account. Does not create a thread.
pub async fn probe(config: &Config, cwd: &Path) -> Result<RuntimeInfo, Error> {
    inspect(config, cwd, async |wire, user_agent| {
        let reply = wire.rpc("account/read", account_request()).await?;
        Ok(RuntimeInfo {
            user_agent,
            account: account(reply)?,
        })
    })
    .await
}

impl Conversation {
    /// Read the App Server's default account without requesting token refresh.
    pub async fn account(&mut self) -> Result<Account, Error> {
        account(self.read_rpc("account/read", account_request()).await?)
    }
    /// Explicit account-wide quota read using the current thread's provider.
    /// This can contact the provider. An unavailable quota is never assumed to be zero.
    pub async fn rate_limits(&mut self) -> Result<RateLimits, Error> {
        let reply = self
            .read_rpc(
                "account/rateLimits/read",
                json!({"threadId":self.opened.id}),
            )
            .await?;
        serde_json::from_value(reply).map_err(|_| Error::InvalidResponse)
    }
}
