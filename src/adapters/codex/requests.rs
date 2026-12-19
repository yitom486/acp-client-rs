use super::{Approval, ApprovalPolicy, Config, FormAnswer, string, wire};
use crate::{
    Error,
    adapters::{
        elicitation::{UrlDecision, UrlRequest},
        forms,
    },
};
use agent_client_protocol::v1::schema::ElicitationSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    future::{Future, poll_fn},
    pin::Pin,
    task::Poll,
};

/// One advertised label and its description.
#[derive(Deserialize)]
pub struct Choice {
    /// Exact text expected by the server.
    pub label: String,
    /// Additional context for the user.
    pub description: String,
}

/// One question in a native input request.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    /// Key used in the response map.
    pub id: String,
    /// Short heading.
    pub header: String,
    /// Prompt for the user.
    pub question: String,
    /// Predefined choices, if any.
    pub options: Option<Vec<Choice>>,
    /// Accept free text alongside existing choices.
    #[serde(default)]
    pub is_other: bool,
    /// Mask the answer in the host UI and avoid logging it.
    #[serde(default)]
    pub is_secret: bool,
}

/// Native questions for a single active turn. Never answered by approval policy.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserInput {
    /// Thread issuing the request.
    pub thread_id: String,
    /// Current turn.
    pub turn_id: String,
    /// Requesting item.
    pub item_id: String,
    /// Whether the server requires a reply to continue.
    pub is_blocking: bool,
    /// All questions in wire order.
    pub questions: Vec<Question>,
}

/// User-supplied answers indexed by question ID. An empty map dismisses the request.
pub type Answers = BTreeMap<String, Vec<String>>;

/// An MCP server requesting user input during the current conversation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpForm {
    /// Current thread.
    pub thread_id: String,
    /// Optional originating turn.
    pub turn_id: Option<String>,
    /// Requesting MCP server.
    pub server_name: String,
    /// Message for the user.
    pub message: String,
    /// Schema to render. The host enforces format hints and business rules.
    pub requested_schema: ElicitationSchema,
}

pub(super) type Callback<I, O> =
    Box<dyn Fn(I) -> Pin<Box<dyn Future<Output = O> + Send>> + Send + Sync>;
impl Config {
    /// Install an asynchronous input handler. Its future must tolerate cancellation.
    pub fn with_user_input<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(UserInput) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Answers> + Send + 'static,
    {
        self.questions = Some(Box::new(move |request| Box::pin(handler(request))));
        self
    }
    /// Handle the supported object-schema subset of Codex openaiForm requests.
    pub fn with_openai_form<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(McpForm) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = FormAnswer> + Send + 'static,
    {
        self.openai_forms = Some(Box::new(move |req| Box::pin(handler(req))));
        self
    }
    /// Opt in to HTTPS requests from explicitly configured MCP servers.
    /// The host must obtain user consent. No link is opened by this library.
    pub fn with_mcp_url<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(UrlRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = UrlDecision> + Send + 'static,
    {
        self.urls = Some(Box::new(move |req| Box::pin(handler(req))));
        self
    }
    /// Handle standard MCP forms independently from tool approvals.
    pub fn with_mcp_form<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(McpForm) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = FormAnswer> + Send + 'static,
    {
        self.forms = Some(Box::new(move |request| Box::pin(handler(request))));
        self
    }
}

async fn input(config: &Config, p: &Value) -> Option<Value> {
    let handler = config.questions.as_ref()?;
    let request: UserInput = serde_json::from_value(p.clone()).ok()?;
    if request.questions.is_empty() || request.item_id.trim().is_empty() {
        return None;
    }
    let mut allowed = BTreeMap::new();
    for q in &request.questions {
        if q.id.trim().is_empty() || q.question.trim().is_empty() {
            return None;
        }
        let mut labels = HashSet::new();
        for c in q.options.iter().flatten() {
            if c.label.trim().is_empty() || !labels.insert(c.label.clone()) {
                return None;
            }
        }
        if allowed.insert(q.id.clone(), (labels, q.is_other)).is_some() {
            return None;
        }
    }
    let mut answers = BTreeMap::new();
    for (id, values) in handler(request).await {
        let (labels, other) = allowed.get(&id)?;
        if values.is_empty()
            || values.iter().any(|v| {
                v.trim().is_empty() || (!other && !labels.is_empty() && !labels.contains(v))
            })
        {
            return None;
        }
        answers.insert(id, json!({"answers":values}));
    }
    Some(json!({"answers":answers}))
}

/// One native Codex tool approval, separate from a user-fillable form.
/// Check the server, tool and arguments. Do not log the arguments.
pub struct McpToolApproval {
    /// Active thread.
    pub thread_id: String,
    /// Active turn.
    pub turn_id: String,
    /// Configured server requesting access.
    pub server_name: String,
    /// Exact native tool name, without a namespace prefix.
    pub tool_name: String,
    /// Tool arguments supplied by the server, if any.
    pub arguments: Option<Value>,
    /// Execution environment, if identified by the server.
    pub environment_id: Option<String>,
}

impl Config {
    /// Decide each native MCP tool call individually. No decision is persisted.
    /// Only applies to explicitly configured servers under OnRequest.
    pub fn with_mcp_approval<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(McpToolApproval) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = bool> + Send + 'static,
    {
        self.tool_approval = Some(Box::new(move |request| Box::pin(handler(request))));
        self
    }
}

async fn approve_tool(config: &Config, p: &Value) -> Option<Value> {
    use crate::adapters::mcp;
    let handler = config.tool_approval.as_ref()?;
    let meta = &p["_meta"];
    if !matches!(config.approval, ApprovalPolicy::OnRequest)
        || meta["codex_approval_kind"] != "mcp_tool_call"
        || p["requestedSchema"] != json!({"type":"object","properties":{}})
    {
        return None;
    }
    let server_name = string(&p["serverName"]).ok()?;
    let tool_name = string(&meta["tool_name"]).ok()?;
    if !config
        .mcp_servers
        .iter()
        .any(|s| mcp::name(s).ok() == Some(server_name))
        || !mcp::valid_tool_name(tool_name)
    {
        return None;
    }
    let environment_id = match &p["environmentId"] {
        Value::Null => None,
        other => Some(string(other).ok()?.to_owned()),
    };
    let request = McpToolApproval {
        thread_id: string(&p["threadId"]).ok()?.into(),
        turn_id: string(&p["turnId"]).ok()?.into(),
        server_name: server_name.into(),
        tool_name: tool_name.into(),
        arguments: meta.get("tool_params").cloned(),
        environment_id,
    };
    handler(request)
        .await
        .then(|| json!({"action":"accept","content":{}}))
}

async fn form(config: &Config, p: &Value) -> Option<Value> {
    if crate::adapters::elicitation::mixed(p) {
        return None;
    }
    if p["_meta"].get("codex_approval_kind").is_some() {
        if p["mode"] != "form" {
            return None;
        }
        return approve_tool(config, p).await;
    }
    let handler = match p["mode"].as_str()? {
        "form" => config.forms.as_ref()?,
        "openaiForm" => config.openai_forms.as_ref()?,
        "url" => {
            let name = string(&p["serverName"]).ok()?;
            if !config
                .mcp_servers
                .iter()
                .any(|s| crate::adapters::mcp::name(s).ok() == Some(name))
            {
                return None;
            }
            let request = UrlRequest::parse(
                p["threadId"].as_str()?,
                Some(name),
                p["elicitationId"].as_str()?,
                p["message"].as_str()?,
                p["url"].as_str()?,
            )?;
            return match config.urls.as_ref()?(request).await {
                UrlDecision::Accept => Some(json!({"action":"accept"})),
                UrlDecision::Decline => Some(json!({"action":"decline"})),
                UrlDecision::Cancel => None,
            };
        }
        _ => return None,
    };
    if p["requestedSchema"]["type"] != "object" || !p["requestedSchema"]["properties"].is_object() {
        return None;
    }
    let request: McpForm = serde_json::from_value(p.clone()).ok()?;
    if request.server_name.trim().is_empty() {
        return None;
    }
    // openaiForm permits richer schemas. Never present a lossy conversion as a supported form.
    if p["mode"] == "openaiForm"
        && (serde_json::to_value(&request.requested_schema).ok()? != p["requestedSchema"]
            || request.requested_schema.properties.values().any(|prop| {
                matches!(
                    prop,
                    agent_client_protocol::v1::schema::ElicitationPropertySchema::Other(_)
                )
            }))
    {
        return None;
    }
    let schema = request.requested_schema.clone();
    match handler(request).await {
        FormAnswer::Decline => Some(json!({"action":"decline"})),
        FormAnswer::Submit(fields) if forms::valid(&schema, &fields) => {
            Some(json!({"action":"accept","content":fields}))
        }
        _ => None,
    }
}

async fn decide(config: &Config, msg: &Value, thread: &str, turn: &str) -> Option<Value> {
    let p = &msg["params"];
    let method = msg["method"].as_str()?;
    if p["threadId"] != thread {
        return None;
    }
    if method == "mcpServer/elicitation/request" && p["turnId"].is_null() {
        return form(config, p).await;
    }
    if p["turnId"] != turn {
        return None;
    }
    match method {
        "item/tool/requestUserInput" => input(config, p).await,
        "mcpServer/elicitation/request" => form(config, p).await,
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
            if matches!(config.approval, ApprovalPolicy::OnRequest)
                && string(&p["itemId"]).is_ok() =>
        {
            let review = config.reviewer.as_ref()?;
            if review(Approval {
                method: method.into(),
                params: p.clone(),
            })
            .await
            {
                Some(json!({"decision":"accept"}))
            } else {
                None
            }
        }
        _ => None,
    }
}

struct Pending<'a> {
    id: Value,
    waiting: bool,
    reply: Pin<Box<dyn Future<Output = Value> + Send + 'a>>,
}

/// Poll host futures in the turn loop so progress, rescission and cancellation
/// remain live while a user is choosing. No detached tasks outlive the turn.
#[derive(Default)]
pub(super) struct Requests<'a>(Vec<Pending<'a>>);
impl<'a> Requests<'a> {
    pub fn add(
        &mut self,
        config: &'a Config,
        msg: Value,
        thread: &'a str,
        turn: &'a str,
    ) -> Result<(), Error> {
        if self.0.len() >= 32 || self.0.iter().any(|r| r.id == msg["id"]) {
            return Err(Error::InvalidResponse);
        }
        let id = msg["id"].clone();
        self.0.push(Pending {
            id,
            waiting: false,
            reply: Box::pin(async move {
                match decide(config, &msg, thread, turn).await {
                    Some(result) => json!({"id":msg["id"],"result":result}),
                    None => wire::declined(&msg),
                }
            }),
        });
        Ok(())
    }

    pub fn waiting(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn resolve(&mut self, id: &Value) -> bool {
        self.0
            .iter()
            .position(|r| r.id == *id)
            .is_some_and(|i| self.0.swap_remove(i).waiting)
    }

    pub async fn ready(&mut self) -> (Value, bool) {
        poll_fn(|cx| {
            for (i, request) in self.0.iter_mut().enumerate() {
                if let Poll::Ready(reply) = request.reply.as_mut().poll(cx) {
                    return Poll::Ready((reply, self.0.swap_remove(i).waiting));
                }
                request.waiting = true;
            }
            Poll::Pending
        })
        .await
    }
}
