//! Native Codex App Server over stdio. A scope owns the process and preserves saved threads.
mod account;
pub use account::{Account, RateBucket, RateLimits, RateWindow, RuntimeInfo, probe};
mod config;
mod events;
mod group;
pub use group::ThreadGroup;
mod history;
mod input;
mod lifecycle;
mod models;
pub use lifecycle::{list_sessions, unarchive};
mod recovery;
mod resources;
pub use resources::{QueuePage, QueuedSubmission, Skill, SkillCatalog};
mod usage;
pub use super::forms::{Field, FormAnswer};
pub use events::{Detail, FileChange, PatchKind, ToolActivity, ToolEvent, ToolInfo, TurnDetail};
pub use history::{HistoryContent, HistoryItem, Pages, TurnSummary};
pub use input::InputModalities;
pub use models::{Model, list_models};
pub use usage::{TokenUsage, Tokens};
mod requests;
#[cfg(feature = "structured-forms")]
mod structured;
pub use requests::{Answers, Choice, McpForm, McpToolApproval, Question, UserInput};
#[cfg(feature = "structured-forms")]
pub use structured::StructuredAnswer;
mod steer;
mod turn;
pub use steer::{Steering, SteeringReceiver, steering};
mod wire;

pub use super::limits::Limits;
use crate::{
    Capabilities, Error, OpenMode, OpenedSession, open_session,
    ports::{Request, SessionBackend},
};
pub use config::{Approval, ApprovalPolicy, CollaborationMode, Config, Sandbox};
use serde_json::{Value, json};
use std::path::Path;
use tokio::time::timeout;
use wire::Wire;

struct Backend<'a> {
    wire: &'a mut Wire,
    params: Value,
    ephemeral: bool,
    model: Option<String>,
    provider: Option<String>,
}

impl SessionBackend for Backend<'_> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            load: false,
        }
    }

    async fn execute(&mut self, _: &Path, request: Request<'_>) -> Result<String, Error> {
        let mut params = self.params.clone();
        let method = match request {
            Request::New => {
                params["ephemeral"] = json!(self.ephemeral);
                "thread/start"
            }
            Request::Resume(id) => {
                params["threadId"] = json!(id);
                params["excludeTurns"] = json!(true);
                "thread/resume"
            }
            Request::Load(_) => return Err(Error::RestoreUnsupported),
        };
        let result = self.wire.rpc(method, params).await?;
        let id = string(&result["thread"]["id"])?;
        if let Some(cwd) = result["thread"].get("cwd")
            && !same_workspace(
                Path::new(string(cwd)?),
                Path::new(string(&self.params["cwd"])?),
            )
        {
            return Err(Error::SessionMismatch);
        }
        verify_settings(&self.params, &result)?;
        self.model = Some(string(&result["model"])?.to_owned());
        self.provider = result
            .get("modelProvider")
            .map(string)
            .transpose()?
            .map(str::to_owned);
        Ok(id.to_owned())
    }
}

// App Server may return a normal drive path for a verbatim Windows cwd.
// Never resolve a peer-supplied path on disk or change the host's storage key.
fn same_workspace(reported: &Path, expected: &Path) -> bool {
    #[cfg(windows)]
    let (reported, expected) = (dunce::simplified(reported), dunce::simplified(expected));
    reported == expected
}

#[cfg(all(test, windows))]
#[test]
fn app_server_path_prefix_does_not_change_workspace_identity() {
    let root = Path::new(r"\\?\D:\projects\demo");
    assert!(same_workspace(Path::new(r"D:\projects\demo"), root));
    assert!(!same_workspace(Path::new(r"D:\projects\other"), root));
    assert!(!same_workspace(Path::new(r"E:\projects\demo"), root));
    assert!(!same_workspace(Path::new(r"projects\demo"), root));
}

fn string(v: &Value) -> Result<&str, Error> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::InvalidResponse)
}

/// A single loaded persistent thread, borrowed within with_session.
pub struct Conversation {
    wire: Option<Wire>,
    shared: bool,
    ended: bool,
    opened: OpenedSession,
    model: String,
    provider: Option<String>,
    catalog: models::Catalog,
    usage: usage::Meter,
    pub(super) events: super::events::Events,
    cwd: std::path::PathBuf,
    required: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    discovered: bool,
    config: Config,
}
impl Conversation {
    /// Children observed via spawnAgent on this thread, without private agent messages.
    pub fn children(&self) -> Vec<super::events::ChildSession> {
        self.events.children()
    }
    /// Observe subsequent activity while the conversation is being driven.
    pub fn subscribe(&self) -> super::events::Subscription {
        self.events.subscribe()
    }
    /// Confirmed thread ID and actual open method.
    pub fn opened(&self) -> &OpenedSession {
        &self.opened
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn settings(&self) -> &Config {
        &self.config
    }
    /// Cached catalog, without a model/list request.
    pub fn cached_models(&self) -> Option<&[Model]> {
        match &self.catalog {
            models::Catalog::Ready(items) => Some(items),
            _ => None,
        }
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn catalog_unsupported(&self) -> bool {
        matches!(self.catalog, models::Catalog::Unsupported)
    }
    /// Whether a local wire remains attached. Does not probe the peer.
    pub fn is_attached(&self) -> bool {
        self.wire.is_some() && !self.ended
    }
    /// Whether the local wire is still attached and its child process has not exited.
    pub fn is_live(&mut self) -> bool {
        !self.ended && self.wire.as_mut().is_some_and(Wire::is_alive)
    }
    /// Model selected for the next turn. Initially reported by the server.
    pub fn model(&self) -> &str {
        &self.model
    }

    async fn read_rpc(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.read_rpc_with(method, params, wire::result).await
    }

    async fn read_rpc_with(
        &mut self,
        method: &str,
        params: Value,
        decode: fn(Value, u64) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let mut wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let response = timeout(
            self.config.limits.setup,
            wire.rpc_with(method, params, decode),
        )
        .await
        .map_err(|_| Error::TimedOut)?;
        // A correlated RPC refusal leaves no unread response on the wire.
        if matches!(
            response,
            Ok(_) | Err(Error::MethodNotFound | Error::Rpc(_) | Error::Cancelled)
        ) {
            self.wire = Some(wire);
        }
        response
    }

    /// Explicitly remove this turn and every subsequent turn from saved history.
    /// Does not undo filesystem edits. Requires a paginated persistent thread.
    pub async fn revert_before(&mut self, turn_id: &str) -> Result<(), Error> {
        if turn_id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let mut wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let result = timeout(
            self.config.limits.setup,
            wire.rpc(
                "thread/revert",
                json!({
                    "threadId":self.opened.id,"beforeTurnId":turn_id
                }),
            ),
        )
        .await
        .map_err(|_| Error::TimedOut)??;
        if result["thread"]["id"] != self.opened.id {
            return Err(Error::SessionMismatch);
        }
        self.wire = Some(wire);
        self.usage = usage::Meter::default();
        Ok(())
    }
}

/// Run a scoped native Codex connection on Tokio with IO and time enabled.
/// Save the opened ID to resume. Teardown preserves history and never retries a turn.
pub async fn with_session<T>(
    config: Config,
    cwd: &Path,
    mode: OpenMode<'_>,
    run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
) -> Result<T, Error> {
    let mut chat = Conversation::open(config, cwd, mode).await?;
    let outcome = run(&mut chat).await;
    let closed = chat.disconnect().await;
    if outcome.is_ok() {
        closed?;
    }
    outcome
}

impl Conversation {
    /// Own a single native App Server session across sequential host calls.
    /// Keep it on one Tokio runtime. Await disconnect before releasing its worker.
    pub async fn open(config: Config, cwd: &Path, mode: OpenMode<'_>) -> Result<Self, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        let (wire, opened, model, provider) = connect(&config, cwd, mode).await?;
        Ok(Self::attached(config, cwd, wire, opened, model, provider))
    }

    fn attached(
        config: Config,
        cwd: &Path,
        wire: Wire,
        opened: OpenedSession,
        model: String,
        provider: Option<String>,
    ) -> Self {
        Self {
            shared: wire.destination().is_some(),
            ended: false,
            events: wire.events.clone(),
            wire: Some(wire),
            usage: usage::Meter::new(opened.method == crate::Method::New),
            opened,
            model,
            provider,
            catalog: models::Catalog::Unknown,
            cwd: cwd.to_owned(),
            required: Default::default(),
            discovered: false,
            config,
        }
    }

    /// Stop App Server without deleting or archiving the remote thread.
    pub async fn disconnect(mut self) -> Result<(), Error> {
        if let Some(mut wire) = self.wire.take() {
            wire.close().await?;
        }
        Ok(())
    }
}

async fn connect(
    config: &Config,
    cwd: &Path,
    mode: OpenMode<'_>,
) -> Result<(Wire, OpenedSession, String, Option<String>), Error> {
    let params = config.thread_params(cwd)?;
    let mut wire = Wire::spawn(config, cwd)?;
    let setup = async {
        initialize(&mut wire, config).await?;
        attach(&mut wire, params, config.ephemeral, cwd, mode).await
    };
    let (opened, model, provider) = timeout(config.limits.setup, setup)
        .await
        .map_err(|_| Error::TimedOut)??;
    Ok((wire, opened, model, provider))
}

async fn attach(
    wire: &mut Wire,
    params: Value,
    ephemeral: bool,
    cwd: &Path,
    mode: OpenMode<'_>,
) -> Result<(OpenedSession, String, Option<String>), Error> {
    let mut backend = Backend {
        wire,
        params,
        ephemeral,
        model: None,
        provider: None,
    };
    let opened = open_session(&mut backend, cwd, mode).await?;
    Ok((
        opened,
        backend.model.ok_or(Error::InvalidResponse)?,
        backend.provider,
    ))
}

async fn initialize(wire: &mut Wire, config: &Config) -> Result<String, Error> {
    let client = json!({
        "name":"acp_client",
        "title":"ACP Client",
        "version":env!("CARGO_PKG_VERSION")
    });
    let mut params_init = json!({"clientInfo":client});
    if config.experimental() {
        params_init["capabilities"] = json!({"experimentalApi":true});
    }
    let init = wire.rpc("initialize", params_init).await?;
    let identity = string(&init["userAgent"])?;
    wire.send(json!({"method":"initialized","params":{}}))
        .await?;
    Ok(identity.to_owned())
}
fn verify_settings(params: &Value, result: &Value) -> Result<(), Error> {
    let sandbox = if params["sandbox"] == "read-only" {
        "readOnly"
    } else {
        "workspaceWrite"
    };
    if result["sandbox"]["type"] != sandbox
        || result["approvalPolicy"] != params["approvalPolicy"]
        || params
            .get("model")
            .is_some_and(|model| result["model"] != *model)
    {
        return Err(Error::Configuration);
    }
    Ok(())
}
