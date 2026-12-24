use super::{Answers, FormAnswer, Limits, McpForm, ToolEvent, UserInput, requests::Callback};
use crate::{
    Error,
    adapters::mcp::{self, McpServer},
};
use agent_client_protocol::v1::schema::McpCapabilities;
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    future::Future,
    path::{Path, PathBuf},
};

/// Workspace access requested from Codex. No unrestricted mode is selected implicitly.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sandbox {
    /// Request a read-only workspace.
    #[default]
    ReadOnly,
    /// Permit writes under Codex's workspace policy.
    WorkspaceWrite,
}

/// A single native request, scoped to the running thread and turn.
/// The parameters can contain sensitive workspace data.
pub struct Approval {
    /// Command or file change approval method.
    pub method: String,
    /// Full App Server parameters.
    pub params: Value,
}

/// Native Codex approval behavior, independent of the sandbox.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalPolicy {
    /// Ask on demand and decline when there is no host reviewer.
    #[default]
    OnRequest,
    /// Run without asking the host for sandbox exceptions.
    Never,
}

/// Opt-in experimental Codex collaboration mode. None leaves the server setting alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollaborationMode {
    /// Normal execution, including returning from a saved plan.
    Default,
    /// Plan mode, allowing the model to request user input.
    Plan,
}

type DetailSink = Box<dyn Fn(super::TurnDetail<'_>) + Send + Sync>;

/// Trusted process and thread settings. Authentication belongs to the local CLI.
pub struct Config {
    /// Executable started directly with app-server --listen stdio://.
    pub program: PathBuf,
    /// Trusted overrides for this App Server process only. Never sent as RPC parameters.
    pub environment: std::collections::BTreeMap<String, String>,
    /// Optional model for both new and resumed threads.
    pub model: Option<String>,
    /// Optional native reasoning effort for every prompt.
    pub effort: Option<String>,
    /// Explicit collaboration override. Enables the experimental App Server API.
    pub collaboration_mode: Option<CollaborationMode>,
    /// Opt into experimental queue inspection and removal on this connection.
    pub experimental_queue: bool,
    /// File access policy.
    pub sandbox: Sandbox,
    /// Whether Codex may ask for approval.
    pub approval: ApprovalPolicy,
    /// Start new threads as ephemeral (`ephemeral: true`, no on-disk rollout).
    /// Applies to `thread/start` only; ignored on `thread/resume`.
    pub ephemeral: bool,
    /// Optional native stdio and HTTP MCP overrides.
    pub mcp_servers: Vec<McpServer>,
    /// Setup, turn, output and cancellation limits.
    pub limits: Limits,
    pub(super) reviewer: Option<Callback<Approval, bool>>,
    pub(super) questions: Option<Callback<UserInput, Answers>>,
    pub(super) tool_approval: Option<Callback<super::McpToolApproval, bool>>,
    pub(super) forms: Option<Callback<McpForm, FormAnswer>>,
    #[cfg(feature = "structured-forms")]
    pub(super) structured_forms: Option<super::structured::Handler>,
    pub(super) openai_forms: Option<Callback<McpForm, FormAnswer>>,
    pub(super) urls: Option<crate::adapters::elicitation::Handler>,
    pub(super) details: Option<DetailSink>,
    pub(super) events: Option<Box<dyn Fn(ToolEvent) + Send + Sync>>,
    trusted: HashSet<(String, String)>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            program: "codex".into(),
            environment: Default::default(),
            model: None,
            effort: None,
            collaboration_mode: None,
            experimental_queue: false,
            sandbox: Sandbox::default(),
            approval: ApprovalPolicy::default(),
            ephemeral: false,
            mcp_servers: vec![],
            limits: Limits::default(),
            reviewer: None,
            questions: None,
            tool_approval: None,
            forms: None,
            #[cfg(feature = "structured-forms")]
            structured_forms: None,
            openai_forms: None,
            urls: None,
            events: None,
            details: None,
            trusted: HashSet::new(),
        }
    }
}
impl Config {
    #[cfg(feature = "runtimes")]
    pub(crate) fn has_turn_details(&self) -> bool {
        self.details.is_some()
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn has_forms(&self) -> bool {
        #[cfg(feature = "structured-forms")]
        if self.structured_forms.is_some() {
            return true;
        }
        self.forms.is_some() || self.openai_forms.is_some()
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn has_reviewer(&self) -> bool {
        self.reviewer.is_some() || self.tool_approval.is_some()
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn has_questions(&self) -> bool {
        self.questions.is_some()
    }
    pub(super) fn experimental(&self) -> bool {
        self.collaboration_mode.is_some() || self.experimental_queue
    }
    /// Sorted `(server, tool)` pairs trusted for automatic approval on this thread.
    pub fn trusted_tools(&self) -> Vec<(String, String)> {
        let mut pairs: Vec<_> = self.trusted.iter().cloned().collect();
        pairs.sort();
        pairs
    }

    /// True if any host callback was pre-installed directly on this config.
    pub fn has_custom_callbacks(&self) -> bool {
        #[cfg(feature = "structured-forms")]
        if self.structured_forms.is_some() {
            return true;
        }
        self.reviewer.is_some()
            || self.questions.is_some()
            || self.tool_approval.is_some()
            || self.forms.is_some()
            || self.openai_forms.is_some()
            || self.urls.is_some()
            || self.details.is_some()
            || self.events.is_some()
    }

    /// Configure native automatic approval for one exact tool of an explicitly
    /// supplied MCP server. This applies on every invocation in this thread.
    pub fn trust_tool(mut self, server: impl Into<String>, tool: impl Into<String>) -> Self {
        self.trusted.insert((server.into(), tool.into()));
        self
    }

    /// Observe tool activity separately from assistant text. The sink must not block.
    /// Progress and output can contain sensitive data.
    pub fn with_tool_events(mut self, handler: impl Fn(ToolEvent) + Send + Sync + 'static) -> Self {
        self.events = Some(Box::new(handler));
        self
    }

    /// Consult a host for a single command or file change. True grants this call only.
    pub fn with_reviewer<F, Fut>(mut self, review: F) -> Self
    where
        F: Fn(Approval) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.reviewer = Some(Box::new(move |r| Box::pin(review(r))));
        self
    }

    pub(super) fn thread_params(&self, cwd: &Path) -> Result<Value, Error> {
        #[cfg(feature = "structured-forms")]
        if self.structured_forms.is_some() && self.openai_forms.is_some() {
            return Err(Error::Configuration);
        }
        if cwd.to_str().is_none()
            || [&self.model, &self.effort]
                .into_iter()
                .flatten()
                .any(|s| s.trim().is_empty())
        {
            return Err(Error::Configuration);
        }
        let sandbox = match self.sandbox {
            Sandbox::ReadOnly => "read-only",
            Sandbox::WorkspaceWrite => "workspace-write",
        };
        let policy = self.approval.as_str();
        let mut params = json!({"cwd":cwd,"sandbox":sandbox,"approvalPolicy":policy});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        mcp::validate_rules(&self.mcp_servers, &self.trusted)?;
        if !self.mcp_servers.is_empty() {
            mcp::validate(&self.mcp_servers, &McpCapabilities::new().http(true))?;
            let mut servers = Map::new();
            for server in &self.mcp_servers {
                let settings = match server {
                    McpServer::Stdio(s) => {
                        let env: Map<_, _> = s
                            .env
                            .iter()
                            .map(|e| (e.name.clone(), json!(e.value)))
                            .collect();
                        json!({"command":s.command,"args":s.args,"env":env})
                    }
                    McpServer::Http(s) => {
                        let headers: Map<_, _> = s
                            .headers
                            .iter()
                            .map(|h| (h.name.clone(), json!(h.value)))
                            .collect();
                        json!({"url":s.url,"http_headers":headers})
                    }
                    _ => return Err(Error::UnsupportedMcp),
                };
                servers.insert(mcp::name(server)?.to_owned(), settings);
            }
            for (server, tool) in &self.trusted {
                let entry = servers.get_mut(server).ok_or(Error::InvalidMcp)?;
                entry["tools"][tool]["approval_mode"] = json!("approve");
            }
            params["config"] = json!({"mcp_servers":servers});
        }
        Ok(params)
    }
}

impl ApprovalPolicy {
    pub(super) fn as_str(&self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnRequest => "on-request",
        }
    }
}
impl super::Conversation {
    /// Select the policy sent on the next and subsequent turns, including after
    /// restoration. Does not change sandbox settings or fixed MCP trust rules.
    pub fn set_approval_policy(&mut self, policy: ApprovalPolicy) -> Result<(), Error> {
        self.wire.as_ref().ok_or(Error::SessionClosed)?;
        self.config.approval = policy;
        Ok(())
    }
}
