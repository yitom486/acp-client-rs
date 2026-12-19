//! Live cursor capabilities. A cursor is scoped to the current connection and session.
use super::Conversation;
use crate::{Error, adapters::acp_v1::classify};
use agent_client_protocol::v1::schema::{
    CursorAnchor, CursorUpdate, RewindSessionRequest, SessionNotification, SessionUpdate,
};
use agent_client_protocol::{JsonRpcMessage, schema::MaybeUndefined};
use futures_util::FutureExt;
use std::collections::BTreeMap;
use tokio::time::timeout;

/// One position explicitly announced by the agent.
#[derive(Clone, Debug)]
pub struct SessionCursor {
    /// The anchor must not change for a given ID.
    pub anchor: CursorAnchor,
    /// The agent currently allows branching here.
    pub fork: bool,
    /// The agent currently allows rewinding here.
    pub rewind: bool,
}
#[derive(Default)]
pub(super) struct Cursors(BTreeMap<String, SessionCursor>);

impl Cursors {
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn update(&mut self, u: CursorUpdate) {
        let id = u.cursor_id.to_string();
        if id.trim().is_empty() {
            return;
        }
        if let Some(anchor) = u.anchor {
            if !matches!(
                anchor,
                CursorAnchor::UserMessage(_)
                    | CursorAnchor::AgentMessage(_)
                    | CursorAnchor::ToolCall(_)
                    | CursorAnchor::Compaction(_)
            ) {
                self.0.remove(&id);
                return;
            }
            if self.0.get(&id).is_some_and(|c| c.anchor != anchor) {
                self.0.remove(&id);
                return;
            }
            if self.0.len() >= 4096 && !self.0.contains_key(&id) {
                return;
            }
            self.0.entry(id.clone()).or_insert(SessionCursor {
                anchor,
                fork: false,
                rewind: false,
            });
        }
        if let Some(c) = self.0.get_mut(&id)
            && !u.capabilities.is_undefined()
        {
            let caps = if let MaybeUndefined::Value(v) = u.capabilities {
                Some(v)
            } else {
                None
            };
            c.fork = caps.as_ref().is_some_and(|v| v.fork.is_some());
            c.rewind = caps.as_ref().is_some_and(|v| v.rewind.is_some());
        }
    }
}

impl Conversation {
    /// Positions observed during live prompts. Reconnects and rewinds invalidate the snapshot.
    pub fn cursors(&self) -> &BTreeMap<String, SessionCursor> {
        &self.host.state.cursors.0
    }

    /// Rewind conversation history to an advertised cursor. Files and external effects persist.
    /// Require both the session_rewound notification and the RPC acknowledgement.
    pub async fn rewind(&mut self, id: &str) -> Result<(), Error> {
        if !self.cursors().get(id).is_some_and(|c| c.rewind) {
            return Err(Error::Configuration);
        }
        let mut route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &mut route.stream;
        let request = RewindSessionRequest::new(stream.session_id().clone(), id.to_owned());
        let result = timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?;
        result.map_err(classify)?;
        let mut confirmed = false;
        while let Some(frame) = stream.read_update().now_or_never() {
            use agent_client_protocol::{Dispatch, v1::SessionMessage};
            let SessionMessage::Message(Dispatch::Notification(n)) =
                frame.map_err(|_| Error::Disconnected)?
            else {
                return Err(Error::InvalidResponse);
            };
            let note =
                SessionNotification::parse_message(n.method(), n.params()).map_err(classify)?;
            if note.session_id != *stream.session_id() {
                return Err(Error::SessionMismatch);
            }
            if let SessionUpdate::SessionRewound(ref r) = note.update {
                if confirmed || r.cursor_id.0.as_ref() != id {
                    return Err(Error::InvalidResponse);
                }
                confirmed = true;
            }
            self.host.state.update(note.update);
            if confirmed {
                break;
            }
        }
        if !confirmed {
            return Err(Error::InvalidResponse);
        }
        self.route = Some(route);
        Ok(())
    }
}
