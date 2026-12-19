use super::{Approval, ApprovalPolicy, Config, FormAnswer, string, wire};
use crate::{Error, adapters::forms};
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
    /// Schema to render. The host enforces individual field constraints.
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
    /// Handle standard MCP forms independently from tool approvals. URL requests are cancelled.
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

async fn form(config: &Config, p: &Value) -> Option<Value> {
    let handler = config.forms.as_ref()?;
    if p["mode"] != "form"
        || p["requestedSchema"]["type"] != "object"
        || !p["requestedSchema"]["properties"].is_object()
    {
        return None;
    }
    let request: McpForm = serde_json::from_value(p.clone()).ok()?;
    if request.server_name.trim().is_empty() {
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
            reply: Box::pin(async move {
                match decide(config, &msg, thread, turn).await {
                    Some(result) => json!({"id":msg["id"],"result":result}),
                    None => wire::declined(&msg),
                }
            }),
        });
        Ok(())
    }

    pub fn resolve(&mut self, id: &Value) {
        self.0.retain(|r| r.id != *id);
    }

    pub async fn ready(&mut self) -> Value {
        poll_fn(|cx| {
            for (i, request) in self.0.iter_mut().enumerate() {
                if let Poll::Ready(reply) = request.reply.as_mut().poll(cx) {
                    self.0.swap_remove(i);
                    return Poll::Ready(reply);
                }
            }
            Poll::Pending
        })
        .await
    }
}
