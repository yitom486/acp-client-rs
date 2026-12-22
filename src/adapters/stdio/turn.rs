use super::{
    AvailableCommand, ClientServices, Conversation, Dialect, StopReason, Stream,
    host::{self, CreateElicitationRequest},
    permissions::{self, Review},
    state::State,
};
use crate::{
    Error,
    adapters::{acp_v1::classify, limits::Idle},
};
use agent_client_protocol::{
    Agent,
    util::MatchDispatch,
    v1::{
        ConnectionTo, SessionMessage,
        schema::{
            CancelNotification, ContentBlock, ContentChunk, RequestPermissionRequest, SessionId,
            SessionNotification, SessionUpdate,
        },
    },
};
use futures_util::{FutureExt, StreamExt};
use std::future::{Future, pending};

impl Conversation {
    /// Await the first command announcement without sending a prompt. A timeout
    /// leaves the session open. Agents need not advertise any commands.
    pub async fn wait_for_commands(
        &mut self,
        limit: std::time::Duration,
    ) -> Result<&[AvailableCommand], Error> {
        if self.route.is_none() {
            return Err(Error::SessionClosed);
        }
        tokio::time::timeout(limit, async {
            while self.host.state.commands.is_none() {
                let stream = &mut self.route.as_mut().ok_or(Error::SessionClosed)?.stream;
                match next(stream, None, None).await? {
                    Event::Snapshot(update) => self.host.state.update(*update),
                    Event::Done(_) => {
                        self.route = None;
                        return Err(Error::SessionClosed);
                    }
                    _ => {}
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::TimedOut)??;
        self.available_commands().ok_or(Error::InvalidResponse)
    }

    /// Stream assistant text in wire order. The synchronous sink must not block.
    /// Other content, including private reasoning and prior turns, stays out of the sink.
    pub async fn prompt(
        &mut self,
        text: &str,
        emit: impl FnMut(&str),
    ) -> Result<StopReason, Error> {
        self.prompt_until(text, pending(), emit).await
    }

    /// Stop when the signal resolves. A pre-cancelled turn sends nothing.
    /// For in-flight cancellation, wait for a terminal response before reuse.
    /// Dropping this future mid-turn requests cancellation without waiting
    /// for acknowledgement and invalidates the conversation.
    pub async fn prompt_until(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<StopReason, Error> {
        self.prompt_blocks_until(vec![text.to_owned().into()], cancel, emit)
            .await
    }

    /// Send one ordered prompt, including text. No extra text is prepended.
    pub async fn prompt_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
        emit: impl FnMut(&str),
    ) -> Result<StopReason, Error> {
        self.prompt_blocks_until(blocks, pending(), emit).await
    }

    pub(crate) fn check_capabilities(&self, blocks: &[ContentBlock]) -> Result<(), Error> {
        let caps = self.prompt_capabilities();
        for block in blocks {
            match block {
                ContentBlock::Image(_) if !caps.image => {
                    return Err(Error::UnsupportedBlock("image"));
                }
                ContentBlock::Audio(_) if !caps.audio => {
                    return Err(Error::UnsupportedBlock("audio"));
                }
                ContentBlock::Resource(_) if !caps.embedded_context => {
                    return Err(Error::UnsupportedBlock("resource"));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// As prompt_until, with all input blocks validated before the turn starts.
    pub async fn prompt_blocks_until(
        &mut self,
        blocks: Vec<ContentBlock>,
        cancel: impl Future<Output = ()>,
        mut emit: impl FnMut(&str),
    ) -> Result<StopReason, Error> {
        crate::prompt::validate(&blocks)?;
        self.check_capabilities(&blocks)?;
        let mut cancel = std::pin::pin!(cancel);
        let limits = self.limits;
        let deadline = tokio::time::sleep(limits.turn);
        tokio::pin!(deadline);
        if self.route.as_ref().ok_or(Error::SessionClosed)?.monitored() {
            tokio::select! {
              biased;
              _=&mut cancel=>return Err(Error::Cancelled),
              _=&mut deadline=>return Err(Error::TimedOut),
              result=self.ensure_mcp()=>result?,
            }
        }
        // session/load can queue history before the open response. It must not
        // become the answer to the first prompt on the restored session.
        let route = self.route.as_mut().ok_or(Error::SessionClosed)?;
        let stream = &mut route.stream;
        loop {
            if cancel.as_mut().now_or_never().is_some() {
                return Err(Error::Cancelled);
            }
            if tokio::time::Instant::now() >= deadline.deadline() {
                return Err(Error::TimedOut);
            }
            if stream.connection().is_incoming_closed() {
                self.route = None;
                return Err(Error::Disconnected);
            }
            let Some(message) = stream.read_update().now_or_never() else {
                break;
            };
            match decode(
                message.map_err(|_| Error::Disconnected)?,
                None,
                stream.session_id(),
            )
            .await?
            {
                Event::Snapshot(update) => self.host.state.update(*update),
                Event::Done(_) => {
                    self.route = None;
                    return Err(Error::SessionClosed);
                }
                _ => {}
            }
        }
        if !route.ready() {
            return Err(Error::McpUnavailable);
        }
        // Only return the stream on a confirmed boundary. A dropped future,
        // timeout without acknowledgement or transport error cannot leak into another turn.
        let mut route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &mut route.stream;
        self.host
            .state
            .events
            .record(|s| s.delivery = crate::adapters::events::Delivery::Attempted);
        stream.send_prompt_blocks(blocks).map_err(classify)?;
        self.host
            .state
            .events
            .record(|s| s.delivery = crate::adapters::events::Delivery::Submitted);
        self.host.state.begin_turn();
        let mut pending = CancelOnDrop {
            connection: stream.connection().clone(),
            session: Some(stream.session_id().clone()),
        };
        let mut extensions = self
            .host
            .extensions
            .start(&self.opened.id, self.host.state.dialect);
        let mut remaining = limits.text_bytes;
        let mut idle = Idle::new(limits.idle);
        // Keep reading the turn while the host decides. Serve requests in order so
        // file/terminal operations and session permission memory stay serialized.
        let (queue, incoming) = tokio::sync::mpsc::channel::<Deferred>(32);
        let handlers = Handlers {
            session: stream.session_id().clone(),
            dialect: self.host.state.dialect,
            services: &self.host.services,
            approvals: &mut self.host.approvals,
            forms: self.host.forms.as_ref(),
            notifications: &self.host.notifications,
            events: self.host.state.events.clone(),
        };
        let mut answers = Box::pin(futures_util::stream::unfold(
            (incoming, handlers),
            async |(mut incoming, mut handlers)| {
                let mut request = incoming.recv().await?;
                let result = respond(request.0.take().unwrap(), Some(&mut handlers)).await;
                Some((result, (incoming, handlers)))
            },
        ));
        let mut waiting = 0usize;
        let interrupt = loop {
            let event = tokio::select! {
                biased;
                _ = &mut cancel => break Error::Cancelled,
                _ = &mut deadline => break Error::TimedOut,
                _ = route.revoked.cancelled() => break Error::McpUnavailable,
                _ = idle.expired(), if waiting == 0 => break Error::IdleTimedOut,
                event = next(stream,Some((&mut self.host.state, &self.host.services)),Some(&mut extensions)) => match event {
                    Ok(event) => event,
                    Err(error) => {
                        pending.session = None;
                        return Err(error);
                    }
                },
                Some(result) = answers.next(), if waiting > 0 => {
                    result?;
                    waiting -= 1;
                    Event::Activity
                }
            };
            match event {
                Event::Request(request) => {
                    queue
                        .try_send(Deferred(Some(*request)))
                        .map_err(|_| Error::InvalidResponse)?;
                    waiting += 1;
                }
                Event::Text(chunk) => {
                    idle.reset();
                    let ContentBlock::Text(text) = &chunk.content else {
                        return Err(Error::InvalidResponse);
                    };
                    let bytes = text.text.len();
                    let Some(left) = remaining.checked_sub(bytes) else {
                        break Error::OutputLimit;
                    };
                    remaining = left;
                    self.host.state.events.record(|s| {
                        s.running = true;
                        if let Some(id) = &chunk.message_id {
                            s.message_id = Some(id.to_string());
                        }
                    });
                    emit(&text.text);
                    self.host
                        .state
                        .events
                        .update(|| SessionUpdate::AgentMessageChunk(*chunk));
                    self.host
                        .state
                        .events
                        .publish(crate::adapters::events::SessionEvent::Output { bytes });
                }
                Event::Snapshot(update) => {
                    idle.reset();
                    self.host.state.update(*update);
                }
                Event::Activity => idle.reset(),
                Event::Other => {}
                Event::Done(reason) => {
                    pending.session = None;
                    self.route = Some(route);
                    return if reason == StopReason::Cancelled {
                        Err(Error::Cancelled)
                    } else {
                        Ok(reason)
                    };
                }
            }
        };
        drop(answers);
        drop(extensions);
        pending.cancel()?;
        await_cancel(stream, limits.cancel_grace).await?;
        self.host
            .state
            .events
            .record(|s| s.outcome = crate::adapters::events::Outcome::Cancelled);
        self.route = Some(route);
        Err(interrupt)
    }
}

// A host may drop the prompt future via select! while keeping the connection open.
// Drop can enqueue the notification, but only prompt_until can await confirmation.
struct CancelOnDrop {
    connection: ConnectionTo<Agent>,
    session: Option<SessionId>,
}

impl CancelOnDrop {
    fn cancel(&mut self) -> Result<(), Error> {
        if let Some(id) = self.session.take() {
            self.connection
                .send_notification(CancelNotification::new(id))
                .map_err(|_| Error::CancelUnconfirmed)?;
        }
        Ok(())
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

async fn await_cancel(stream: &mut Stream, grace: std::time::Duration) -> Result<(), Error> {
    let deadline = tokio::time::sleep(grace);
    tokio::pin!(deadline);
    // Check the deadline even if the peer continuously supplies late chunks.
    loop {
        let event = tokio::select! {
            biased;
            _ = &mut deadline => return Err(Error::CancelUnconfirmed),
            event = next(stream,None,None) => event,
        };
        match event {
            Ok(Event::Done(StopReason::Cancelled)) => return Ok(()),
            Ok(Event::Done(_)) | Err(_) => return Err(Error::CancelUnconfirmed),
            Ok(_) => {}
        }
    }
}

enum Event {
    Request(Box<agent_client_protocol::Dispatch>),
    Text(Box<ContentChunk>),
    Done(StopReason),
    Snapshot(Box<SessionUpdate>),
    Activity,
    Other,
}

async fn next(
    stream: &mut Stream,
    host: Option<(&mut State, &ClientServices)>,
    extensions: Option<&mut tokio::sync::mpsc::Receiver<agent_client_protocol::v1::Dispatch>>,
) -> Result<Event, Error> {
    let connection = stream.connection().clone();
    let message = tokio::select! {
        biased;
        Some(ext)=async{match extensions{Some(rx)=>rx.recv().await,None=>pending().await}}=>SessionMessage::Message(ext),
        message = stream.read_update() => message.map_err(|_|Error::Disconnected)?,
        _ = connection.incoming_closed() => return Err(Error::Disconnected),
    };
    // ACP 5.9 can enqueue a synthetic internal error for a pending RPC on EOF.
    // Preserve real RPC errors on live transports and completed replies before EOF.
    if matches!(&message, SessionMessage::PromptResponse(Err(e)) if e.code == agent_client_protocol::ErrorCode::INTERNAL_ERROR)
        && connection.is_incoming_closed()
    {
        return Err(Error::Disconnected);
    }
    decode(message, host, stream.session_id()).await
}

async fn decode(
    message: SessionMessage,
    host: Option<(&mut State, &ClientServices)>,
    session: &SessionId,
) -> Result<Event, Error> {
    let dispatch = match message {
        SessionMessage::PromptResponse(reply) => {
            let dialect = host
                .as_ref()
                .map(|(state, _)| state.dialect)
                .unwrap_or_default();
            return match reply.map_err(|e| dialect.error(e)) {
                Ok(reply) => {
                    if let Some((state, _)) = host {
                        state.usage = reply.usage;
                        state.reply_meta = reply.meta;
                    }
                    Ok(Event::Done(reply.stop_reason))
                }
                Err(Error::Cancelled) => Ok(Event::Done(StopReason::Cancelled)),
                Err(error) => Err(error),
            };
        }
        SessionMessage::Message(dispatch) => dispatch,
        _ => return Err(Error::SessionClosed),
    };
    let dispatch = dispatch.into_raw();
    if matches!(dispatch, agent_client_protocol::Dispatch::Request(..)) {
        if host.is_some() {
            return Ok(Event::Request(Box::new(dispatch)));
        }
        respond(dispatch, None).await?;
        return Ok(Event::Activity);
    }
    if let (Some((state, _)), agent_client_protocol::Dispatch::Notification(n)) = (&host, &dispatch)
        && state.dialect.notification(n.method()).is_some()
        && Dialect::child(n.params(), session.0.as_ref(), &state.events)
    {
        return Ok(Event::Activity);
    }
    let (state, services) = match host {
        Some((state, services)) => (Some(state), Some(services)),
        None => (None, None),
    };
    let mut state = state;
    let mut event = Event::Other;
    MatchDispatch::new(dispatch)
        .if_notification(async |note: SessionNotification| {
            if &note.session_id != session {
                return Ok(());
            }
            event = Event::Activity;
            if let Some(services) = services {
                if let (SessionUpdate::Notice(notice), Some(display)) =
                    (&note.update, &services.notices)
                {
                    display(notice);
                }
                if let (SessionUpdate::AgentThoughtChunk(chunk), Some(send)) =
                    (&note.update, &services.thoughts)
                    && let ContentBlock::Text(text) = &chunk.content
                {
                    send(&text.text);
                }
                services.observe_title(session, &note.update);
                services.observe_diffs(session, &note.update);
            }
            if let Some(s) = state.as_mut()
                && let Some(notice) = s.dialect.notice(&note.update)
            {
                s.vendor_notice(notice);
                return Ok(());
            }
            if let SessionUpdate::AgentMessageChunk(chunk) = note.update {
                if matches!(chunk.content, ContentBlock::Text(_)) {
                    event = Event::Text(Box::new(chunk));
                } else if let Some(s) = state.as_ref() {
                    s.events.update(|| SessionUpdate::AgentMessageChunk(chunk));
                }
            } else if let Some(state) = state.as_mut() {
                state.update(note.update);
            } else if matches!(
                &note.update,
                SessionUpdate::AvailableCommandsUpdate(_)
                    | SessionUpdate::ConfigOptionUpdate(_)
                    | SessionUpdate::CurrentModeUpdate(_)
                    | SessionUpdate::UsageUpdate(_)
            ) {
                // Keep session state while waiting for commands or draining queued history.
                // Never enable approval or file callbacks outside a live turn.
                event = Event::Snapshot(Box::new(note.update));
            }
            Ok(())
        })
        .await
        .otherwise_ignore()
        .map_err(classify)?;
    Ok(event)
}

// These requests arrived during a turn but the host has not yet seen them.
// Never invoke callbacks from Drop or let a subsequent turn claim a reply.
struct Deferred(Option<agent_client_protocol::Dispatch>);

impl Drop for Deferred {
    fn drop(&mut self) {
        if let Some(agent_client_protocol::Dispatch::Request(req, reply)) = self.0.take() {
            let cancelled = match req.method() {
                "session/request_permission" | "cursor/ask_question" | "cursor/create_plan" => {
                    serde_json::json!({"outcome":{"outcome":"cancelled"}})
                }
                "elicitation/create" => serde_json::json!({"action":"cancel"}),
                _ => return,
            };
            let _ = reply.respond(cancelled);
        }
    }
}

struct Handlers<'a> {
    session: SessionId,
    dialect: Dialect,
    services: &'a ClientServices,
    approvals: &'a mut permissions::Approvals,
    forms: Option<&'a host::FormHandler>,
    notifications: &'a super::notifications::Notifications,
    events: crate::adapters::events::Events,
}

async fn respond(
    dispatch: agent_client_protocol::Dispatch,
    host: Option<&mut Handlers<'_>>,
) -> Result<(), Error> {
    let dispatch = if let Some(h) = host.as_ref() {
        let Some(message) = h
            .services
            .extension(h.session.0.as_ref(), h.dialect, dispatch)
            .await?
        else {
            return Ok(());
        };
        message
    } else {
        dispatch
    };
    if matches!(&dispatch,agent_client_protocol::Dispatch::Request(req,_) if req.method().starts_with("fs/")||req.method().starts_with("terminal/"))
        && let agent_client_protocol::Dispatch::Request(req, reply) = dispatch
    {
        match host {
            Some(host) => {
                host.services
                    .handle(host.session.0.as_ref(), req.method(), req.params(), reply)
                    .await
            }
            None => reply.respond_with_error(agent_client_protocol::Error::method_not_found()),
        }
        .map_err(classify)?;
        return Ok(());
    }
    let (approvals, forms, channel) = match host {
        Some(h) => (
            Some(&mut *h.approvals),
            h.forms,
            Some((h.notifications, &h.events)),
        ),
        None => (None, None, None),
    };
    let (forms, schema) = match &dispatch {
        agent_client_protocol::Dispatch::Request(req, _)
            if req.method() == "elicitation/create"
                && !crate::adapters::elicitation::mixed(req.params()) =>
        {
            (forms, req.params().get("requestedSchema").cloned())
        }
        _ => (None, None),
    };
    let params = match &dispatch {
        agent_client_protocol::Dispatch::Request(req, _)
            if req.method() == "session/request_permission" =>
        {
            req.params().clone()
        }
        _ => serde_json::Value::Null,
    };
    MatchDispatch::new(dispatch)
        .if_request(async |request: RequestPermissionRequest, reply| {
            permissions::respond(approvals, Review { request, params }, reply).await
        })
        .await
        .if_request(async |request: CreateElicitationRequest, reply| {
            host::form(forms, channel, request, schema.as_ref(), reply).await
        })
        .await
        .otherwise_ignore()
        .map_err(classify)?;
    Ok(())
}
