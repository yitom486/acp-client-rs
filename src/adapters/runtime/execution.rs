//! Per-turn controls and receipts shared by standalone and grouped sessions.
use super::{
    PromptRequest, PromptResponse, StopReason, UsageSnapshot, native, session::codex_response,
};
use crate::{
    Error,
    adapters::{
        codex,
        events::{Delivery, Events, Execution, Outcome},
        stdio,
    },
    prompt::ContentBlock,
};
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Independent control of exactly one invocation, even when provider IDs repeat.
#[derive(Clone)]
pub struct TurnHandle {
    cancel: CancellationToken,
    steering: Option<codex::Steering>,
    progress: watch::Receiver<Execution>,
}
impl TurnHandle {
    /// Hold only the receipt until completion, without keeping steering open.
    pub(super) fn completion(
        &self,
        events: &Events,
    ) -> impl FnOnce(&Result<TurnReport, Error>) + use<> {
        let observer = events
            .observer
            .clone()
            .map(|sink| (sink, self.progress.clone()));
        move |result| {
            if let Some((sink, progress)) = observer {
                let snapshot = progress.borrow().clone();
                sink.finish(&snapshot, result);
            }
        }
    }
    /// Signal this invocation. Await the result to learn whether cancellation won.
    pub fn cancel(&self) -> bool {
        if self.snapshot().outcome != Outcome::Pending || self.cancel.is_cancelled() {
            return false;
        }
        self.cancel.cancel();
        true
    }
    /// Append ordered content. Never converted into a new prompt.
    pub async fn steer_blocks(&self, blocks: Vec<ContentBlock>) -> Result<(), Error> {
        let channel = self.steering.as_ref().ok_or(Error::MethodNotFound)?;
        if self.cancel.is_cancelled() || self.snapshot().outcome != Outcome::Pending {
            return Err(Error::SessionClosed);
        }
        channel.steer_blocks(blocks).await
    }
    /// Append text to this active turn.
    pub async fn steer(&self, text: &str) -> Result<(), Error> {
        self.steer_blocks(vec![text.to_owned().into()]).await
    }
    /// Latest evidence, retained after the result or a dropped future.
    pub fn snapshot(&self) -> Execution {
        self.progress.borrow().clone()
    }
    /// Wait for newer evidence. Intermediate snapshots can coalesce.
    pub async fn changed(&mut self) -> Option<Execution> {
        self.progress.changed().await.ok()?;
        Some(self.snapshot())
    }
}

/// Successful terminal response. On error consult the handle's execution snapshot.
#[derive(Debug)]
pub struct TurnReport {
    /// ACP stop reason, original metadata and provider usage.
    pub response: PromptResponse,
    /// Explicit accounting scopes.
    pub usage: UsageSnapshot,
    /// Final transport and native correlation evidence.
    pub execution: Execution,
}

/// Drive this future to completion. Keep the handle for cancellation and reconciliation.
pub type TurnFuture<'a> = futures_util::future::LocalBoxFuture<'a, Result<TurnReport, Error>>;

pub(super) struct Control {
    progress: Arc<watch::Sender<Execution>>,
    cancel: CancellationToken,
    input: Option<codex::SteeringReceiver>,
}
impl Drop for Control {
    fn drop(&mut self) {
        self.progress.send_if_modified(|s| {
            if s.outcome != Outcome::Pending {
                return false;
            }
            s.outcome = if s.delivery == Delivery::NotSent {
                Outcome::NotSent
            } else {
                Outcome::Unknown
            };
            true
        });
    }
}
impl Control {
    pub fn new(
        req: &PromptRequest,
        steer: bool,
        input: Option<codex::SteeringReceiver>,
    ) -> Result<(TurnHandle, Self), Error> {
        if req.meta.is_some() {
            return Err(Error::Configuration);
        }
        crate::prompt::validate(&req.prompt)?;
        let (progress, rx) = watch::channel(Execution {
            session_id: req.session_id.clone(),
            request_id: None,
            turn_id: None,
            message_id: None,
            delivery: Delivery::NotSent,
            accepted: false,
            queued: false,
            running: false,
            outcome: Outcome::Pending,
        });
        let input = match (steer, input) {
            (false, Some(_)) => return Err(Error::MethodNotFound),
            (true, None) => Some(codex::steering().1),
            (_, existing) => existing,
        };
        let steering = input.as_ref().map(codex::SteeringReceiver::sender);
        let cancel = CancellationToken::new();
        Ok((
            TurnHandle {
                progress: rx,
                steering,
                cancel: cancel.clone(),
            },
            Self {
                progress: Arc::new(progress),
                input,
                cancel,
            },
        ))
    }
    pub fn track(&self, events: &mut Events) {
        events.progress = Some(Arc::downgrade(&self.progress));
    }
    pub async fn run(
        mut self,
        mut chat: Target<'_>,
        req: PromptRequest,
    ) -> Result<TurnReport, Error> {
        self.track(chat.events());
        let cancel = self.cancel.cancelled();
        let result = match chat {
            Target::Acp(c) => c
                .prompt_blocks_until(req.prompt, cancel, |_| {})
                .await
                .map(|r| (c.prompt_response(r), UsageSnapshot::acp(c))),
            Target::Codex(c) => c
                .prompt_blocks_steerable(
                    req.prompt,
                    self.input.take().ok_or(Error::MethodNotFound)?,
                    cancel,
                    |_| {},
                )
                .await
                .map(|_| {
                    (
                        codex_response(c, StopReason::EndTurn),
                        UsageSnapshot::codex(c),
                    )
                }),
            Target::Native(c) => c
                .prompt(req.prompt, self.input.take(), cancel, |_| {})
                .await
                .map(|_| {
                    (
                        PromptResponse::new(c.reason).usage(c.usage.clone()),
                        UsageSnapshot::native(c),
                    )
                }),
        };
        self.progress.send_modify(|s| {
            if s.outcome == Outcome::Pending {
                s.outcome = match &result {
                    Ok(_) => Outcome::Completed,
                    Err(_) if s.delivery == Delivery::NotSent => Outcome::NotSent,
                    Err(Error::Cancelled) => Outcome::Cancelled,
                    Err(Error::CancelUnconfirmed) => Outcome::CancelUnconfirmed,
                    Err(Error::TurnFailed) => Outcome::Failed,
                    Err(_) => Outcome::Unknown,
                };
            }
        });
        result.map(|(response, usage)| TurnReport {
            response,
            usage,
            execution: self.progress.borrow().clone(),
        })
    }
}

pub(super) enum Target<'a> {
    Acp(&'a mut stdio::Conversation),
    Codex(&'a mut codex::Conversation),
    Native(&'a mut native::Chat),
}
impl Target<'_> {
    pub fn events(&mut self) -> &mut Events {
        match self {
            Self::Acp(c) => c.events_mut(),
            Self::Codex(c) => &mut c.events,
            Self::Native(c) => &mut c.events,
        }
    }
}
