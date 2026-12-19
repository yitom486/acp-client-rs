use super::{
    AvailableCommand, Conversation, StopReason, Stream,
    host::{self, CreateElicitationRequest, Host},
    permissions::{self, Review},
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
use futures_util::FutureExt;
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
                match next(stream, None, &Idle::new(None)).await? {
                    Event::Commands(list) => self.host.state.commands(list),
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

    /// As prompt_until, with all input blocks validated before the turn starts.
    pub async fn prompt_blocks_until(
        &mut self,
        blocks: Vec<ContentBlock>,
        cancel: impl Future<Output = ()>,
        mut emit: impl FnMut(&str),
    ) -> Result<StopReason, Error> {
        crate::prompt::validate(&blocks)?;
        let caps = self.prompt_capabilities();
        for block in &blocks {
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
            match decode(message.map_err(|_| Error::Disconnected)?, None).await? {
                Event::Commands(list) => self.host.state.commands(list),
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
        stream.send_prompt_blocks(blocks).map_err(classify)?;
        self.host.state.usage = None;
        let mut pending = CancelOnDrop {
            connection: stream.connection().clone(),
            session: Some(stream.session_id().clone()),
        };
        let mut remaining = limits.text_bytes;
        let mut idle = Idle::new(limits.idle);
        let interrupt =
            loop {
                let event = tokio::select! {
                    biased;
                    _ = &mut cancel => break Error::Cancelled,
                    _ = &mut deadline => break Error::TimedOut,
                    event = next(stream, Some(&mut self.host), &idle) => match event {
                        Err(Error::IdleTimedOut) => break Error::IdleTimedOut,
                        Ok(event) => event,
                        Err(error) => {
                            pending.session = None;
                            return Err(error);
                        }
                    },
                };
                match event {
                    Event::Text(chunk) => {
                        idle.reset();
                        let Some(left) = remaining.checked_sub(chunk.len()) else {
                            break Error::OutputLimit;
                        };
                        remaining = left;
                        emit(&chunk);
                        self.host.state.events.publish(
                            crate::adapters::events::SessionEvent::Output { bytes: chunk.len() },
                        );
                    }
                    Event::Commands(list) => {
                        idle.reset();
                        self.host.state.commands(list);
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
        pending.cancel()?;
        await_cancel(stream, limits.cancel_grace).await?;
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
    let idle = Idle::new(None);
    // Check the deadline even if the peer continuously supplies late chunks.
    loop {
        let event = tokio::select! {
            biased;
            _ = &mut deadline => return Err(Error::CancelUnconfirmed),
            event = next(stream, None, &idle) => event,
        };
        match event {
            Ok(Event::Done(StopReason::Cancelled)) => return Ok(()),
            Ok(Event::Done(_)) | Err(_) => return Err(Error::CancelUnconfirmed),
            Ok(_) => {}
        }
    }
}

enum Event {
    Text(String),
    Done(StopReason),
    Commands(Vec<AvailableCommand>),
    Activity,
    Other,
}

async fn next(stream: &mut Stream, host: Option<&mut Host>, idle: &Idle) -> Result<Event, Error> {
    let connection = stream.connection().clone();
    let message = tokio::select! {
        biased;
        _ = idle.expired() => return Err(Error::IdleTimedOut),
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
    tokio::select! {
        biased;
        event = decode(message, host) => event,
        _ = connection.incoming_closed() => Err(Error::Disconnected),
    }
}

async fn decode(message: SessionMessage, host: Option<&mut Host>) -> Result<Event, Error> {
    let dispatch = match message {
        SessionMessage::PromptResponse(reply) => {
            return match reply.map_err(classify) {
                Ok(reply) => {
                    if let Some(host) = host {
                        host.state.usage = reply.usage;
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
    let (approvals, forms, state) = match host {
        Some(host) => (
            Some(&mut host.approvals),
            host.forms.as_ref(),
            Some(&mut host.state),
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
    let mut event = Event::Other;
    MatchDispatch::new(dispatch.into_raw())
        .if_notification(async |note: SessionNotification| {
            event = Event::Activity;
            if let SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) = note.update
            {
                event = Event::Text(text.text);
            } else if let SessionUpdate::AvailableCommandsUpdate(snapshot) = note.update {
                event = Event::Commands(snapshot.available_commands);
            } else if let Some(state) = state {
                state.update(note.update);
            }
            Ok(())
        })
        .await
        .if_request(async |request: RequestPermissionRequest, reply| {
            event = Event::Activity;
            permissions::respond(approvals, Review { request, params }, reply).await
        })
        .await
        .if_request(async |request: CreateElicitationRequest, reply| {
            event = Event::Activity;
            host::form(forms, request, schema.as_ref(), reply).await
        })
        .await
        .otherwise_ignore()
        .map_err(classify)?;
    Ok(event)
}
