//! Decisions are scoped to one open conversation, never to an agent process or user.
use crate::{
    Error,
    adapters::mcp::{self, McpServer},
};
pub use agent_client_protocol::v1::schema::RequestPermissionRequest;
use agent_client_protocol::{
    Responder,
    v1::schema::{
        PermissionOptionKind, RequestPermissionOutcome as Outcome,
        RequestPermissionResponse as Response, SelectedPermissionOutcome,
    },
};
use serde_json::Value;
use std::{collections::HashSet, future::Future, pin::Pin};

/// Automatic decisions apply only to unambiguous one-time grants.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    /// Consult the host unless an explicit trusted MCP rule matches.
    #[default]
    Manual,
    /// Remember a host-approved, identical request for this live session only.
    Session,
    /// Allow ordinary permission requests once, including non-MCP tools.
    Auto,
}

/// A host review includes extension data that the typed ACP schema may omit.
/// Treat all fields as untrusted and potentially sensitive.
pub struct Review {
    /// Typed v1 request with the agent's advertised options.
    pub request: RequestPermissionRequest,
    /// Original parameters, including dialect warnings and questions.
    pub params: Value,
}

/// A registered, unambiguous MCP request. Only the host knows the authenticated
/// account, workspace, tool registration and durable conversation identity.
pub struct McpToolApproval {
    /// Configured service name.
    pub server_name: String,
    /// Exact tool name without the namespace.
    pub tool_name: String,
    /// Full one-shot request, including untrusted input and the live session ID.
    pub review: Review,
}

type ToolCheck =
    Box<dyn Fn(McpToolApproval) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;
type Decision = Pin<Box<dyn Future<Output = Option<String>> + Send>>;

/// Host policy. By default, unanswered permission requests are cancelled.
#[derive(Default)]
pub struct Permissions {
    mode: PermissionMode,
    tool_approval: Option<ToolCheck>,
    trusted: HashSet<(String, String)>,
    reviewer: Option<Box<dyn Fn(Review) -> Decision + Send + Sync>>,
}

impl Permissions {
    /// Start with a mode and no trusted rules or reviewer.
    pub fn new(mode: PermissionMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// Check an ordinary namespaced MCP request with the host on every call.
    /// The result overrides Auto, tool trust and session memory for this call.
    /// Return false on lookup failure. True selects only a unique allow_once.
    pub fn with_mcp_approval<F, Fut>(mut self, check: F) -> Self
    where
        F: Fn(McpToolApproval) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.tool_approval = Some(Box::new(move |request| Box::pin(check(request))));
        self
    }

    /// Trust one exact tool on a server supplied to this session.
    /// The peer must provide a structured, unambiguous MCP tool name.
    pub fn trust_tool(mut self, server: impl Into<String>, tool: impl Into<String>) -> Self {
        self.trusted.insert((server.into(), tool.into()));
        self
    }

    /// Configured permission mode for this session.
    pub fn mode(&self) -> PermissionMode {
        self.mode
    }

    /// Sorted `(server, tool)` pairs trusted for automatic one-time grants.
    pub fn trusted_tools(&self) -> Vec<(String, String)> {
        let mut pairs: Vec<_> = self.trusted.iter().cloned().collect();
        pairs.sort();
        pairs
    }

    /// True if a custom reviewer or MCP approval callback was installed.
    pub fn has_custom_callbacks(&self) -> bool {
        self.reviewer.is_some() || self.tool_approval.is_some()
    }

    /// Review requests without an automatic decision. Return an advertised option ID
    /// or None to cancel. The future is dropped if the turn or request is cancelled.
    pub fn with_reviewer<F, Fut>(mut self, review: F) -> Self
    where
        F: Fn(Review) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<String>> + Send + 'static,
    {
        self.reviewer = Some(Box::new(move |r| Box::pin(review(r))));
        self
    }
}

pub(super) struct Approvals {
    policy: Permissions,
    servers: Vec<String>,
    remembered: HashSet<String>,
}

impl Approvals {
    pub(super) fn has_reviewer(&self) -> bool {
        self.policy.reviewer.is_some() || self.policy.tool_approval.is_some()
    }
    pub(super) fn reset(&mut self) {
        self.remembered.clear();
    }
    pub(super) fn new(policy: Permissions, servers: &[McpServer]) -> Result<Self, Error> {
        let servers = mcp::validate_rules(servers, &policy.trusted)?;
        Ok(Self {
            policy,
            servers,
            remembered: HashSet::new(),
        })
    }

    // Both common MCP prefixes may collide when server names contain underscores.
    // Reject every ambiguous match, even if only one of the servers is trusted.
    fn resolve_tool(&self, name: &str) -> Option<(String, String)> {
        let mut matched = None;
        for server in &self.servers {
            for prefix in [format!("mcp_{server}_"), format!("mcp__{server}__")] {
                if let Some(tool) = name.strip_prefix(&prefix) {
                    if matched.is_some() || !mcp::valid_tool_name(tool) {
                        return None;
                    }
                    matched = Some((server.clone(), tool.to_owned()));
                }
            }
        }
        matched
    }

    async fn choose(&self, review: Review) -> Option<(String, Option<String>)> {
        let request = &review.request;
        let mut ids = HashSet::new();
        for o in &request.options {
            let id = o.option_id.to_string();
            if id.trim().is_empty() || !ids.insert(id) {
                return None;
            }
        }
        if ids.is_empty() || request.tool_call.tool_call_id.to_string().trim().is_empty() {
            return None;
        }
        let mut allows = request
            .options
            .iter()
            .filter(|o| o.kind == PermissionOptionKind::AllowOnce);
        let once = allows
            .next()
            .filter(|_| allows.next().is_none() && ordinary(&review, self.policy.mode))
            .map(|o| o.option_id.to_string());
        let mut remember = None;
        if let Some(id) = &once {
            let call = &request.tool_call.fields;
            let name = call.name.as_deref().unwrap_or_default();
            if let Some(check) = &self.policy.tool_approval
                && name.starts_with("mcp_")
            {
                let (server_name, tool_name) = self.resolve_tool(name)?;
                return check(McpToolApproval {
                    server_name,
                    tool_name,
                    review,
                })
                .await
                .then(|| (id.clone(), None));
            }
            if self.policy.mode == PermissionMode::Auto
                || (!self.policy.trusted.is_empty()
                    && self
                        .resolve_tool(name)
                        .is_some_and(|t| self.policy.trusted.contains(&t)))
            {
                return Some((id.clone(), None));
            }
            if self.policy.mode == PermissionMode::Session
                && !name.trim().is_empty()
                && call.raw_input.is_some()
            {
                let mut params = review.params.clone();
                params["toolCall"].as_object_mut()?.remove("toolCallId");
                let key = serde_json::to_string(&params).ok()?;
                if key.len() <= 4096 {
                    if self.remembered.contains(&key) {
                        return Some((id.clone(), None));
                    }
                    remember = Some(key);
                }
            }
        }
        let id = self.policy.reviewer.as_ref()?(review).await?;
        if !ids.contains(&id) {
            return None;
        }
        if once.as_ref() != Some(&id) {
            remember = None;
        }
        Some((id, remember))
    }
}

fn has_nonempty_meta(meta: Option<&agent_client_protocol::v1::schema::Meta>) -> bool {
    meta.is_some_and(|m| !m.is_empty())
}

fn strip_optional_nulls(obj: &mut serde_json::Map<String, Value>, fields: &[&str]) {
    for &field in fields {
        if obj.get(field).is_some_and(Value::is_null) {
            obj.remove(field);
        }
    }
}

fn strip_empty_meta(obj: &mut serde_json::Map<String, Value>) {
    if obj
        .get("_meta")
        .is_some_and(|v| v.is_null() || v.as_object().is_some_and(serde_json::Map::is_empty))
    {
        obj.remove("_meta");
    }
}

fn normalize_standard_params(params: &Value) -> Value {
    let mut normalized = params.clone();
    let Some(root) = normalized.as_object_mut() else {
        return normalized;
    };
    strip_empty_meta(root);
    strip_optional_nulls(root, &["kind", "nonAutoApprovable", "securityWarning"]);
    if let Some(call) = root.get_mut("toolCall").and_then(Value::as_object_mut) {
        strip_empty_meta(call);
        strip_optional_nulls(
            call,
            &[
                "kind",
                "status",
                "title",
                "name",
                "content",
                "locations",
                "rawInput",
                "rawOutput",
            ],
        );
        if let Some(locations) = call.get_mut("locations").and_then(Value::as_array_mut) {
            for loc in locations {
                if let Some(obj) = loc.as_object_mut() {
                    strip_empty_meta(obj);
                    strip_optional_nulls(obj, &["line"]);
                }
            }
        }
        if let Some(content) = call.get_mut("content").and_then(Value::as_array_mut) {
            for item in content {
                if let Some(obj) = item.as_object_mut() {
                    strip_empty_meta(obj);
                    strip_optional_nulls(obj, &["oldText"]);
                }
            }
        }
    }
    if let Some(options) = root.get_mut("options").and_then(Value::as_array_mut) {
        for opt in options {
            if let Some(obj) = opt.as_object_mut() {
                strip_empty_meta(obj);
            }
        }
    }
    normalized
}

// Unknown extension fields, questions and security metadata need host review.
// Never infer the identity of a trusted tool from a human-readable title.
fn ordinary(review: &Review, mode: PermissionMode) -> bool {
    let params = &review.params;
    if review.is_question()
        || params
            .get("kind")
            .is_some_and(|v| !v.is_null() && v != "permission")
        || params
            .get("nonAutoApprovable")
            .is_some_and(|v| !v.is_null() && v != false)
        || !params["securityWarning"].is_null()
        || has_nonempty_meta(review.request.meta.as_ref())
        || has_nonempty_meta(review.request.tool_call.meta.as_ref())
        || review
            .request
            .options
            .iter()
            .any(|o| has_nonempty_meta(o.meta.as_ref()))
    {
        return false;
    }
    // The SDK is deliberately permissive on decode. If a field was lost or
    // normalized (including unrecognized security extensions), consult the host.
    let Ok(mut standard) = serde_json::to_value(&review.request) else {
        return false;
    };
    let normalized = normalize_standard_params(params);
    standard = normalize_standard_params(&standard);
    for key in ["kind", "nonAutoApprovable", "securityWarning"] {
        if let Some(value) = normalized.get(key) {
            standard[key] = value.clone();
        }
    }
    // Antigravity embeds a tool_call event in the permission request. Its
    // discriminator is not part of ToolCallUpdate. Accept only this exact
    // marker for explicit Auto, preserving all other fields for comparison.
    if mode == PermissionMode::Auto && normalized["toolCall"]["sessionUpdate"] == "tool_call" {
        standard["toolCall"]["sessionUpdate"] = Value::from("tool_call");
    }
    standard == normalized
}

pub(super) async fn respond(
    approvals: Option<&mut Approvals>,
    review: Review,
    reply: Responder<Response>,
) -> Result<(), agent_client_protocol::Error> {
    let key = super::host::answer(reply, Response::new(Outcome::Cancelled), async {
        let (id, key) = approvals.as_deref()?.choose(review).await?;
        Some((
            Response::new(Outcome::Selected(SelectedPermissionOutcome::new(id))),
            key,
        ))
    })
    .await?;
    if let (Some(state), Some(key)) = (approvals, key.flatten())
        && state.remembered.len() < 128
    {
        state.remembered.insert(key);
    }
    Ok(())
}

impl super::Conversation {
    /// Replace the host policy between turns. Successful replacement forgets all
    /// prior session grants. Invalid rules leave the current policy untouched.
    pub fn set_permissions(&mut self, permissions: Permissions) -> Result<(), Error> {
        self.route.as_ref().ok_or(Error::SessionClosed)?;
        let approvals = Approvals::new(permissions, &self.backend.servers)?;
        self.host.approvals = approvals;
        Ok(())
    }
}
