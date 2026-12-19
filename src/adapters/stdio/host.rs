use super::permissions::Approvals;
pub use crate::adapters::forms::{Field, FormAnswer};
pub use agent_client_protocol::v1::schema::{CreateElicitationRequest, ElicitationAcceptAction};
use agent_client_protocol::{
    JsonRpcResponse, Responder,
    v1::schema::{
        ClientCapabilities, CreateElicitationResponse, ElicitationAction, ElicitationCapabilities,
        ElicitationFormCapabilities, ElicitationMode, ElicitationScope,
    },
};
use std::{future::Future, pin::Pin};

type FormFuture = Pin<Box<dyn Future<Output = FormAnswer> + Send>>;

/// Opt in to session-scoped ACP forms. URLs and non-session questions are unsupported.
pub struct FormHandler(Box<dyn Fn(CreateElicitationRequest) -> FormFuture + Send + Sync>);
impl FormHandler {
    /// The callback must yield while waiting for user input and tolerate cancellation.
    pub fn new<F, Fut>(handler: F) -> Self
    where
        F: Fn(CreateElicitationRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = FormAnswer> + Send + 'static,
    {
        Self(Box::new(move |req| Box::pin(handler(req))))
    }
}

pub(super) struct Host {
    pub state: super::state::State,
    pub approvals: Approvals,
    pub forms: Option<FormHandler>,
}

impl Host {
    pub fn capabilities(&self) -> ClientCapabilities {
        let caps = ClientCapabilities::new();
        if self.forms.is_some() {
            caps.elicitation(
                ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()),
            )
        } else {
            caps
        }
    }
}

// An interrupted review must send the protocol-specific cancellation response.
// Dropping the SDK responder alone would send a generic error.
struct Pending<T: JsonRpcResponse>(Option<(Responder<T>, T)>);
impl<T: JsonRpcResponse> Drop for Pending<T> {
    fn drop(&mut self) {
        if let Some((reply, cancelled)) = self.0.take() {
            let _ = reply.respond(cancelled);
        }
    }
}

pub(super) async fn answer<T: JsonRpcResponse, R>(
    reply: Responder<T>,
    cancelled: T,
    decision: impl Future<Output = Option<(T, R)>>,
) -> Result<Option<R>, agent_client_protocol::Error> {
    let signal = reply.cancellation();
    let mut pending = Pending(Some((reply, cancelled)));
    let result = tokio::select! {
        biased;
        _ = signal.cancelled() => None,
        value = decision => value,
    };
    let (reply, fallback) = pending.0.take().unwrap();
    if let Some((response, value)) = result
        && !signal.is_cancelled()
    {
        reply.respond(response)?;
        return Ok(Some(value));
    }
    reply.respond(fallback)?;
    Ok(None)
}

pub(super) async fn form(
    handler: Option<&FormHandler>,
    req: CreateElicitationRequest,
    reply: Responder<CreateElicitationResponse>,
) -> Result<(), agent_client_protocol::Error> {
    answer(
        reply,
        CreateElicitationResponse::new(ElicitationAction::Cancel),
        async {
            let action = resolve_form(handler?, req).await?;
            Some((CreateElicitationResponse::new(action), ()))
        },
    )
    .await?;
    Ok(())
}

async fn resolve_form(
    handler: &FormHandler,
    req: CreateElicitationRequest,
) -> Option<ElicitationAction> {
    let ElicitationMode::Form(mode) = &req.mode else {
        return None;
    };
    if !matches!(mode.scope, ElicitationScope::Session(_)) {
        return None;
    }
    let schema = &mode.requested_schema;
    let fields = match (handler.0)(req.clone()).await {
        FormAnswer::Cancel => return None,
        FormAnswer::Decline => return Some(ElicitationAction::Decline),
        FormAnswer::Submit(fields) => fields,
    };
    if !crate::adapters::forms::valid(schema, &fields) {
        return None;
    }
    Some(ElicitationAction::Accept(
        ElicitationAcceptAction::new().content(fields),
    ))
}
