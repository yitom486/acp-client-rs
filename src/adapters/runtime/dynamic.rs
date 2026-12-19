//! Scoped checkout for dynamically overlapping turns. The caller polls each
//! future. They share a single driver, never a mutex held over an await.
use super::*;
use crate::adapters::{
    events::Events,
    runtime::{
        Execution, TurnFuture, TurnHandle,
        execution::{Control, Target},
    },
};
use futures_util::future::BoxFuture;

/// Local route state. Ready does not guarantee future remote availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// No local attachment.
    Missing,
    /// Available to start a request.
    Ready,
    /// A dynamic invocation owns the route.
    Busy,
    /// Lost transport or uncertain boundary. Release and restore explicitly.
    Invalid,
}

enum Owned {
    Acp(Box<stdio::Conversation>),
    Codex(Box<codex::Conversation>),
    Native(Box<native::Chat>),
}
impl Owned {
    fn target(&mut self) -> Target<'_> {
        match self {
            Self::Acp(c) => Target::Acp(c),
            Self::Codex(c) => Target::Codex(c),
            Self::Native(c) => Target::Native(c),
        }
    }
}

pub(super) struct Slot {
    returned: oneshot::Receiver<Owned>,
    pub events: Events,
    pub controls: Controls,
    snapshot: crate::adapters::runtime::CapabilitySnapshot,
    handle: TurnHandle,
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.handle.cancel();
    }
}

// Constructed before the first poll. Even dropping an unpolled future returns
// the original session. In-flight drops rely on the adapter's invalidation.
struct Loan {
    chat: Option<Owned>,
    restore: Option<oneshot::Sender<Owned>>,
    unregister: Option<Box<dyn FnOnce() + Send>>,
}
impl Drop for Loan {
    fn drop(&mut self) {
        if let Some(remove) = self.unregister.take() {
            remove();
        }
        if let (Some(sender), Some(chat)) = (self.restore.take(), self.chat.take()) {
            let _ = sender.send(chat);
        }
    }
}

impl SessionGroup<'_> {
    pub(super) fn collect_turns(&mut self) {
        self.busy.retain(|_, slot| {
            let Ok(chat) = slot.returned.try_recv() else {
                return true;
            };
            match (&mut self.sessions, chat) {
                (Sessions::Acp(Some(g)), Owned::Acp(c)) => g.checkin(*c),
                (Sessions::Codex(Some(g)), Owned::Codex(c)) => g.checkin(*c),
                (Sessions::Native(v), Owned::Native(c)) => v.push(*c),
                _ => unreachable!("session backend changed"),
            }
            false
        });
    }
    pub(super) fn idle(&mut self, id: &SessionId) -> Result<(), Error> {
        self.collect_turns();
        if self.busy.contains_key(id) {
            return Err(Error::SessionAlreadyOpen);
        }
        Ok(())
    }
    /// Query without sending traffic or waiting for any other session.
    pub fn session_state(&mut self, id: &SessionId) -> SessionState {
        self.collect_turns();
        if self.busy.contains_key(id) {
            return SessionState::Busy;
        }
        if !self.session_ids().contains(id) {
            return SessionState::Missing;
        }
        let live = match &self.sessions {
            Sessions::Native(v) => v.iter().any(|c| c.opened.id == id.0.as_ref() && c.live()),
            _ => self.controls(id).is_ok(),
        };
        if live {
            SessionState::Ready
        } else {
            SessionState::Invalid
        }
    }

    /// Read-only evidence for all currently reserved dynamic turns, in no
    /// particular order. Includes turns whose futures have not been polled.
    pub fn active_turns(&mut self) -> Vec<Execution> {
        self.collect_turns();
        self.busy
            .values()
            .map(|slot| slot.handle.snapshot())
            .collect()
    }

    /// Signal only the current dynamic turns. Returns the number of new local
    /// cancellation signals, not confirmations. Keep driving every future to its
    /// terminal result before disconnecting. Later submissions are unaffected.
    pub fn cancel_active(&mut self) -> usize {
        self.collect_turns();
        self.busy
            .values()
            .filter(|slot| slot.handle.cancel())
            .count()
    }

    async fn with_target<T>(
        &mut self,
        id: &SessionId,
        op: impl AsyncFnOnce(Target<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.idle(id)?;
        let key = id.0.as_ref();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => g.run(key, async move |c| op(Target::Acp(c)).await).await,
            Sessions::Codex(Some(g)) => g.run(key, async move |c| op(Target::Codex(c)).await).await,
            Sessions::Native(v) => {
                let i = index(v, key)?;
                if !v[i].live() {
                    return Err(Error::SessionClosed);
                }
                op(Target::Native(&mut v[i])).await
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
    /// Require this configured tool on one idle route. Does not grant permission.
    pub async fn require_mcp_tool(
        &mut self,
        id: &SessionId,
        server: &str,
        tool: &str,
    ) -> Result<(), Error> {
        self.with_target(id, async |t| t.require_mcp_tool(server, tool))
            .await
    }
    /// Register a session-specific ACP monitor. Codex checks its own catalog.
    pub async fn monitor_mcp(
        &mut self,
        id: &SessionId,
        server: &str,
    ) -> Result<stdio::McpMonitor, Error> {
        self.with_target(id, async |t| t.monitor_mcp(server)).await
    }
    /// Check only the selected idle route's registered requirements without prompting.
    pub async fn ensure_mcp(&mut self, id: &SessionId) -> Result<(), Error> {
        self.with_target(id, async |t| t.ensure_mcp().await).await
    }
    /// Fetch the selected route's model catalog. Pi uses provider/model IDs.
    pub async fn model_ids(&mut self, id: &SessionId) -> Result<Vec<String>, Error> {
        self.with_target(id, async |target| target.model_ids().await)
            .await
    }
    /// Force a Codex or Pi catalog query on this idle route only.
    pub async fn refresh_model_ids(&mut self, id: &SessionId) -> Result<Vec<String>, Error> {
        self.with_target(id, async |target| target.refresh_model_ids().await)
            .await
    }
    /// Select a model on an idle session.
    pub async fn select_model(&mut self, id: &SessionId, model: &str) -> Result<(), Error> {
        self.with_target(id, async |target| target.select_model(model).await)
            .await
    }
    /// Change thinking level or Claude's token budget for a single route.
    pub async fn set_thinking(&mut self, id: &SessionId, value: &str) -> Result<(), Error> {
        self.with_target(id, async |target| target.set_thinking(value).await)
            .await
    }
    /// Change the mode of a single idle ACP session.
    pub async fn set_mode(&mut self, id: &SessionId, mode: &str) -> Result<(), Error> {
        self.run_acp(id, async |chat| chat.set_mode(mode).await)
            .await
    }
    /// Apply a declared config option only to the selected idle ACP session.
    pub async fn set_config_option(
        &mut self,
        id: &SessionId,
        key: &str,
        value: impl Into<stdio::SessionConfigOptionValue>,
    ) -> Result<(), Error> {
        let value = value.into();
        self.run_acp(id, async move |chat| {
            chat.set_config_option(key, value).await
        })
        .await
    }
    /// Query registered commands. None means the catalog has not arrived.
    pub async fn command_names(&mut self, id: &SessionId) -> Result<Option<Vec<String>>, Error> {
        self.with_target(id, async |target| target.command_names().await)
            .await
    }

    /// Borrow one idle ACP route for protocol-specific configuration, MCP or lifecycle operations.
    pub async fn run_acp<T>(
        &mut self,
        id: &SessionId,
        op: impl AsyncFnOnce(&mut stdio::Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.idle(id)?;
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => g.run(id.0.as_ref(), op).await,
            Sessions::Acp(None) => Err(Error::ResourceNotFound),
            _ => Err(Error::MethodNotFound),
        }
    }

    /// Borrow one idle Codex route including its catalog, history and permission policy.
    pub async fn run_codex<T>(
        &mut self,
        id: &SessionId,
        op: impl AsyncFnOnce(&mut codex::Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.idle(id)?;
        match &mut self.sessions {
            Sessions::Codex(Some(g)) => g.run(id.0.as_ref(), op).await,
            Sessions::Codex(None) => Err(Error::ResourceNotFound),
            _ => Err(Error::MethodNotFound),
        }
    }

    /// Check an idle Codex thread's saved turn status. A missing record is
    /// inconclusive and must never authorize automatic resubmission.
    pub async fn saved_turn(
        &mut self,
        id: &SessionId,
        turn_id: &str,
    ) -> Result<Option<codex::TurnSummary>, Error> {
        self.run_codex(id, async |chat| chat.saved_turn(turn_id).await)
            .await
    }

    /// Latest capabilities, or the start snapshot for a busy session.
    pub fn capabilities(
        &mut self,
        id: &SessionId,
    ) -> Result<crate::adapters::runtime::CapabilitySnapshot, Error> {
        use crate::adapters::runtime::CapabilitySnapshot as Snapshot;
        self.collect_turns();
        if let Some(slot) = self.busy.get(id) {
            return Ok(slot.snapshot.clone());
        }
        let key = id.0.as_ref();
        Ok(match &self.sessions {
            Sessions::Acp(Some(g)) => Snapshot::acp(g.conversation(key)?),
            Sessions::Codex(Some(g)) => Snapshot::codex(g.conversation(key)?),
            Sessions::Native(v) => Snapshot::native(&v[index(v, key)?]),
            _ => return Err(Error::ResourceNotFound),
        }
        .with_native_observer(self.sink.native.is_some()))
    }
    /// Latest counters for an idle route. For a dynamic invocation await its TurnReport.
    pub fn usage_snapshot(
        &mut self,
        id: &SessionId,
    ) -> Result<crate::adapters::runtime::UsageSnapshot, Error> {
        use crate::adapters::runtime::UsageSnapshot;
        self.idle(id)?;
        let key = id.0.as_ref();
        Ok(match &self.sessions {
            Sessions::Acp(Some(g)) => UsageSnapshot::acp(g.conversation(key)?),
            Sessions::Codex(Some(g)) => UsageSnapshot::codex(g.conversation(key)?),
            Sessions::Native(v) => UsageSnapshot::native(&v[index(v, key)?]),
            _ => return Err(Error::ResourceNotFound),
        })
    }

    /// Check ordered input against the idle route without submitting a prompt.
    /// Codex media may require a model catalog RPC. This does not reserve the
    /// route, approve tools, verify credentials or guarantee later acceptance.
    pub async fn preflight(&mut self, request: &PromptRequest) -> Result<(), Error> {
        if request.meta.is_some() {
            return Err(Error::Configuration);
        }
        let blocks = &request.prompt;
        crate::prompt::validate(blocks)?;
        self.with_target(&request.session_id, async |target| match target {
            Target::Acp(chat) => chat.check_capabilities(blocks),
            Target::Codex(chat) => chat.native_input(blocks.clone()).await.map(drop),
            Target::Native(chat) => chat.prompt_frame(blocks.clone(), "0").map(drop),
        })
        .await
    }

    /// Reserve exactly one idle route. Poll the returned future concurrently with
    /// subsequent group operations, e.g. with join!, a LocalSet or FuturesUnordered.
    /// No queue, background turn task, automatic replay or session-ID cancellation.
    pub fn start_turn(
        &mut self,
        req: PromptRequest,
    ) -> Result<(TurnHandle, TurnFuture<'static>), Error> {
        let id = req.session_id.clone();
        self.idle(&id)?;
        let controls = self.controls(&id)?;
        let snapshot = self.capabilities(&id)?;
        let (handle, control) = Control::new(&req, controls.steer, None)?;
        let key = id.0.as_ref();
        let mut unregister = None;
        let driver: BoxFuture<'static, Error>;
        let mut chat = match &mut self.sessions {
            Sessions::Acp(Some(g)) => {
                let (c, d) = g.checkout(key)?;
                driver = d;
                Owned::Acp(Box::new(c))
            }
            Sessions::Codex(Some(g)) => {
                let (c, d, remove) = g.checkout(key)?;
                driver = d;
                unregister = Some(remove);
                Owned::Codex(Box::new(c))
            }
            Sessions::Native(v) => {
                let i = index(v, key)?;
                if !v[i].live() {
                    return Err(Error::SessionClosed);
                }
                driver = Box::pin(std::future::pending());
                Owned::Native(Box::new(v.swap_remove(i)))
            }
            _ => return Err(Error::ResourceNotFound),
        };
        let (restore, returned) = oneshot::channel();
        let mut target = chat.target();
        let events = target.events();
        self.sink.install(&id, events);
        let finish = handle.completion(events);
        self.busy.insert(
            id,
            Slot {
                handle: handle.clone(),
                controls,
                snapshot,
                events: events.clone(),
                returned,
            },
        );
        let mut loan = Loan {
            chat: Some(chat),
            restore: Some(restore),
            unregister,
        };
        let run = async move {
            let result = tokio::select! {
                biased;
                result=control.run(loan.chat.as_mut().unwrap().target(),req)=>result,
                error=driver=>Err(error),
            };
            drop(loan);
            finish(&result);
            result
        };
        Ok((handle, Box::pin(run)))
    }
}
