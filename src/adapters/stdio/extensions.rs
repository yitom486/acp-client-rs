//! Route vendor messages by root session. Only exclusive connections allow missing IDs.
use super::{ClientServices, Dialect, Host, dialect::Extension};
use agent_client_protocol::{Error, Handled, Responder, v1::Dispatch};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    pin::Pin,
    sync::{Arc, Mutex},
};
use tokio::sync::mpsc;

#[derive(Default, Clone)]
pub(super) struct Router(Arc<Mutex<Routes>>);
#[derive(Default)]
struct Routes {
    shared: bool,
    active: std::collections::HashMap<String, Active>,
}
struct Active {
    dialect: Dialect,
    tx: mpsc::Sender<Dispatch>,
}
impl Router {
    pub fn share(&self) {
        self.0.lock().unwrap().shared = true;
    }
    pub fn start(&self, session: &str, dialect: Dialect) -> mpsc::Receiver<Dispatch> {
        let (tx, rx) = mpsc::channel(8);
        let mut routes = self.0.lock().unwrap();
        routes.active.retain(|_, a| !a.tx.is_closed());
        routes
            .active
            .insert(session.to_owned(), Active { dialect, tx });
        rx
    }
    pub fn route(&self, message: Dispatch) -> Result<Handled<Dispatch>, Error> {
        let routes = self.0.lock().unwrap();
        let target = match &message {
            Dispatch::Request(req, _) => {
                let active = match req.params().get("sessionId") {
                    Some(id) => id.as_str().and_then(|id| routes.active.get(id)),
                    None if !routes.shared => routes.active.values().next(),
                    None => None,
                };
                active.filter(|a| a.dialect.request(req.method()).is_some())
            }
            Dispatch::Notification(n) => n.params()["rootSessionId"]
                .as_str()
                .and_then(|id| routes.active.get(id))
                .filter(|a| a.dialect.notification(n.method()).is_some()),
            _ => None,
        };
        if let Some(a) = target.filter(|a| !a.tx.is_closed()) {
            if let Err(err) = a.tx.try_send(message)
                && let Dispatch::Request(_, reply) = err.into_inner()
            {
                reply.respond_with_error(Error::internal_error())?;
            }
            return Ok(Handled::Yes);
        }
        Ok(Handled::No {
            message,
            retry: false,
        })
    }
}

/// A host-visible Cursor question. Answers must use the supplied option IDs.
#[derive(Clone, Debug)]
pub struct Question {
    /// Provider question ID.
    pub id: String,
    /// Untrusted display text.
    pub prompt: String,
    /// Whether multiple choices are permitted.
    pub multiple: bool,
    /// Option identifiers and labels.
    pub options: Vec<(String, String)>,
}
type Answers = Option<Vec<Vec<String>>>;
pub(super) type Questions =
    Box<dyn Fn(Vec<Question>) -> Pin<Box<dyn Future<Output = Answers> + Send>> + Send + Sync>;
impl ClientServices {
    /// Ask the host to answer in question order. None cancels the whole request.
    pub fn cursor_questions<F>(
        mut self,
        handler: impl Fn(Vec<Question>) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Answers> + Send + 'static,
    {
        self.questions = Some(Box::new(move |questions| Box::pin(handler(questions))));
        self
    }
    pub(super) async fn ask(&self, params: &Value, reply: Responder) -> Result<(), Error> {
        let cancel = json!({"outcome":{"outcome":"cancelled"}});
        let Some(handler) = &self.questions else {
            return reply.respond(cancel);
        };
        let Some(items) = questions(&params["questions"]) else {
            return reply.respond_with_error(Error::invalid_params());
        };
        let signal = reply.cancellation();
        let selections = tokio::select! {
            biased;
            _=signal.cancelled()=>None,
            value=handler(items.clone())=>value,
        };
        let Some(selections) = selections else {
            return reply.respond(cancel);
        };
        if selections.len() != items.len() {
            return reply.respond_with_error(Error::invalid_params());
        }
        let mut answers = Vec::new();
        for (q, ids) in items.iter().zip(selections) {
            let mut seen = HashSet::new();
            if ids.is_empty()
                || (!q.multiple && ids.len() != 1)
                || ids
                    .iter()
                    .any(|id| !seen.insert(id) || !q.options.iter().any(|(k, _)| k == id))
            {
                return reply.respond_with_error(Error::invalid_params());
            }
            answers.push(json!({"questionId":q.id,"selectedOptionIds":ids}));
        }
        reply.respond(json!({"outcome":{"outcome":"answered","answers":answers}}))
    }
}

fn questions(data: &Value) -> Option<Vec<Question>> {
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
    };
    let mut items = Vec::new();
    let mut ids = HashSet::new();
    for q in data.as_array()? {
        let id = text(&q["id"])?;
        if !ids.insert(id.clone()) {
            return None;
        }
        let mut options = Vec::new();
        let mut keys = HashSet::new();
        for o in q["options"].as_array()? {
            let key = text(&o["id"])?;
            if !keys.insert(key.clone()) {
                return None;
            }
            options.push((key, text(&o["label"])?));
        }
        if options.is_empty() {
            return None;
        }
        items.push(Question {
            id,
            prompt: text(&q["prompt"])?,
            multiple: q["allowMultiple"] == true,
            options,
        });
    }
    (!items.is_empty()).then_some(items)
}

pub(super) type PlanHandler =
    Box<dyn Fn(String) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;
impl ClientServices {
    /// Review a Cursor plan independently of tool permissions. Default to cancellation.
    pub fn cursor_plan<F>(mut self, review: impl Fn(String) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = bool> + Send + 'static,
    {
        self.plan = Some(Box::new(move |text| Box::pin(review(text))));
        self
    }
    async fn review_plan(&self, params: &Value, reply: Responder) -> Result<(), Error> {
        let mut text = None;
        for key in ["plan", "overview"] {
            if !params[key].is_null() && !params[key].is_string() {
                return reply.respond_with_error(Error::invalid_params());
            }
            if text.is_none() {
                text = params[key].as_str().filter(|s| !s.trim().is_empty());
            }
        }
        let Some(text) = text else {
            return reply.respond_with_error(Error::invalid_params());
        };
        let cancelled = json!({"outcome":{"outcome":"cancelled"}});
        super::host::answer(reply, cancelled, async {
            if self.plan.as_ref()?(text.to_owned()).await {
                Some((json!({"outcome":{"outcome":"accepted"}}), ()))
            } else {
                None
            }
        })
        .await?;
        Ok(())
    }
}

impl Host {
    pub(super) async fn extension(
        &self,
        session: &str,
        dispatch: agent_client_protocol::Dispatch,
    ) -> Result<Option<agent_client_protocol::Dispatch>, crate::Error> {
        use crate::adapters::acp_v1::classify;
        use agent_client_protocol::Dispatch;
        let dialect = self.state.dialect;
        match dispatch {
            Dispatch::Request(req, reply) => {
                let Some(action) = dialect.request(req.method()) else {
                    return Ok(Some(Dispatch::Request(req, reply)));
                };
                if req
                    .params()
                    .get("sessionId")
                    .is_some_and(|id| id != session)
                {
                    return Err(crate::Error::SessionMismatch);
                }
                match action {
                    Extension::Question => self.services.ask(req.params(), reply).await,
                    Extension::Plan => self.services.review_plan(req.params(), reply).await,
                    Extension::Child => reply.respond_with_error(Error::method_not_found()),
                }
                .map_err(classify)?;
                Ok(None)
            }
            Dispatch::Notification(ref n)
                if matches!(dialect.notification(n.method()), Some(Extension::Child))
                    && Dialect::child(n.params(), session, &self.state.events) =>
            {
                Ok(None)
            }
            other => Ok(Some(other)),
        }
    }
}
