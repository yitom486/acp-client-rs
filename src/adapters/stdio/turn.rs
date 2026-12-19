use super::{
    Conversation, StopReason, Stream,
    host::{self, CreateElicitationRequest, Host},
    permissions::{self, Review},
};
use crate::{Error, adapters::acp_v1::classify};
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
            let Some(message) = stream.read_update().now_or_never() else {
                break;
            };
            if matches!(
                decode(message.map_err(classify)?, None).await?,
                Event::Done(_)
            ) {
                self.route = None;
                return Err(Error::SessionClosed);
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
        let interrupt = loop {
            let event = tokio::select! {
                biased;
                _ = &mut cancel => break Error::Cancelled,
                _ = &mut deadline => break Error::TimedOut,
                event = next(stream, Some(&mut self.host)) => match event {
                    Ok(event) => event,
                    Err(error) => {
                        pending.session = None;
                        return Err(error);
                    }
                },
            };
            match event {
                Event::Text(chunk) => {
                    let Some(left) = remaining.checked_sub(chunk.len()) else {
                        break Error::OutputLimit;
                    };
                    remaining = left;
                    emit(&chunk);
                }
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
    // Check the deadline even if the peer continuously supplies late chunks.
    loop {
        let event = tokio::select! {
            biased;
            _ = &mut deadline => return Err(Error::CancelUnconfirmed),
            event = next(stream, None) => event,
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
    Other,
}

async fn next(stream: &mut Stream, host: Option<&mut Host>) -> Result<Event, Error> {
    let connection = stream.connection().clone();
    let message = tokio::select! {
        biased;
        message = stream.read_update() => message.map_err(classify)?,
        _ = connection.incoming_closed() => return Err(Error::Disconnected),
    };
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
            if let SessionUpdate::AgentMessageChunk(ContentChunk {
                content: ContentBlock::Text(text),
                ..
            }) = note.update
            {
                event = Event::Text(text.text);
            } else if let Some(state) = state {
                state.update(note.update);
            }
            Ok(())
        })
        .await
        .if_request(async |request: RequestPermissionRequest, reply| {
            permissions::respond(approvals, Review { request, params }, reply).await
        })
        .await
        .if_request(async |request: CreateElicitationRequest, reply| {
            host::form(forms, request, reply).await
        })
        .await
        .otherwise_ignore()
        .map_err(classify)?;
    Ok(event)
}
