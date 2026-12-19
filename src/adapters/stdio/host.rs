use super::permissions::Approvals;
use crate::adapters::elicitation::{Handler, UrlDecision, UrlRequest};
pub use crate::adapters::forms::{Field, FormAnswer};
pub use agent_client_protocol::v1::schema::{CreateElicitationRequest, ElicitationAcceptAction};
use agent_client_protocol::{
    JsonRpcResponse, Responder,
    v1::schema::{
        ClientCapabilities, CreateElicitationResponse, ElicitationAction, ElicitationCapabilities,
        ElicitationFormCapabilities, ElicitationMode, ElicitationScope, ElicitationUrlCapabilities,
    },
};
use std::{future::Future, pin::Pin};

type FormFuture = Pin<Box<dyn Future<Output = FormAnswer> + Send>>;

/// Separate opt-ins for session-scoped forms and URL requests.
#[derive(Default)]
pub struct FormHandler {
    form: Option<Box<dyn Fn(CreateElicitationRequest) -> FormFuture + Send + Sync>>,
    url: Option<Handler>,
}
impl FormHandler {
    /// The callback must yield while waiting for user input and tolerate cancellation.
    pub fn new<F, Fut>(handler: F) -> Self
    where
        F: Fn(CreateElicitationRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = FormAnswer> + Send + 'static,
    {
        Self {
            form: Some(Box::new(move |req| Box::pin(handler(req)))),
            url: None,
        }
    }

    /// Ask the user before proceeding to an external HTTPS destination.
    pub fn with_url<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(UrlRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = UrlDecision> + Send + 'static,
    {
        self.url = Some(Box::new(move |req| Box::pin(handler(req))));
        self
    }
}

pub(super) struct Host {
    pub notifications: super::notifications::Notifications,
    pub extensions: super::extensions::Router,
    pub services: super::ClientServices,
    pub state: super::state::State,
    pub approvals: Approvals,
    pub forms: Option<FormHandler>,
}

impl Host {
    pub fn capabilities(&self, caps: ClientCapabilities) -> ClientCapabilities {
        let Some(h) = &self.forms else {
            return caps;
        };
        let mut elicitation = ElicitationCapabilities::new();
        if h.form.is_some() {
            elicitation = elicitation.form(ElicitationFormCapabilities::new());
        }
        if h.url.is_some() {
            elicitation = elicitation.url(ElicitationUrlCapabilities::new());
        }
        if h.form.is_none() && h.url.is_none() {
            return caps;
        }
        caps.elicitation(elicitation)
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
    let Some((reply, (response, value))) = decision_or_cancel(reply, cancelled, decision).await?
    else {
        return Ok(None);
    };
    reply.respond(response)?;
    Ok(Some(value))
}

pub(super) async fn decision_or_cancel<T: JsonRpcResponse, R>(
    reply: Responder<T>,
    cancelled: T,
    decision: impl Future<Output = Option<R>>,
) -> Result<Option<(Responder<T>, R)>, agent_client_protocol::Error> {
    let signal = reply.cancellation();
    let mut pending = Pending(Some((reply, cancelled)));
    let result = tokio::select! {
        biased;
        _ = signal.cancelled() => None,
        value = decision => value,
    };
    let (reply, fallback) = pending.0.take().unwrap();
    if let Some(value) = result
        && !signal.is_cancelled()
    {
        return Ok(Some((reply, value)));
    }
    reply.respond(fallback)?;
    Ok(None)
}

pub(super) async fn form(
    handler: Option<&FormHandler>,
    notifications: Option<(
        &super::notifications::Notifications,
        &crate::adapters::events::Events,
    )>,
    req: CreateElicitationRequest,
    schema: Option<&serde_json::Value>,
    reply: Responder<CreateElicitationResponse>,
) -> Result<(), agent_client_protocol::Error> {
    let accepted = answer(
        reply,
        CreateElicitationResponse::new(ElicitationAction::Cancel),
        async {
            if let ElicitationMode::Form(form) = &req.mode
                && !crate::adapters::forms::representable(&form.requested_schema, schema?)
            {
                return None;
            }
            let url = if let ElicitationMode::Url(mode) = &req.mode {
                let id = mode.elicitation_id.to_string();
                let (feed, events) = notifications?;
                Some(feed.reserve(id, events)?)
            } else {
                None
            };
            let action = resolve_form(handler?, req).await?;
            let tracked = url.filter(|_| matches!(action, ElicitationAction::Accept(_)));
            Some((CreateElicitationResponse::new(action), tracked))
        },
    )
    .await?;
    if let Some(Some(reservation)) = accepted {
        reservation.accept();
    }
    Ok(())
}

async fn resolve_form(
    handler: &FormHandler,
    req: CreateElicitationRequest,
) -> Option<ElicitationAction> {
    if let ElicitationMode::Url(mode) = &req.mode {
        let ElicitationScope::Session(scope) = &mode.scope else {
            return None;
        };
        let link = UrlRequest::parse(
            &scope.session_id.to_string(),
            None,
            &mode.elicitation_id.to_string(),
            &req.message,
            &mode.url,
        )?;
        return Some(match handler.url.as_ref()?(link).await {
            UrlDecision::Accept => ElicitationAction::Accept(ElicitationAcceptAction::new()),
            UrlDecision::Decline => ElicitationAction::Decline,
            UrlDecision::Cancel => ElicitationAction::Cancel,
        });
    }
    let ElicitationMode::Form(mode) = &req.mode else {
        return None;
    };
    if !matches!(mode.scope, ElicitationScope::Session(_)) {
        return None;
    }
    let schema = &mode.requested_schema;
    let fields = match handler.form.as_ref()?(req.clone()).await {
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
