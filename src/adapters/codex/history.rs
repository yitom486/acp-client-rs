use super::{Conversation, ToolInfo, string};
use crate::Error;
use serde_json::{Value, json};
use std::collections::HashSet;
use tokio::time::timeout;

/// Saved turn metadata. Use its ID to read individual items.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSummary {
    /// Native turn ID.
    pub id: String,
    /// Native turn status, including failed and interrupted turns.
    pub status: String,
}

/// Conversation content suitable for replay in a separate history view.
#[derive(Clone, PartialEq, Eq)]
pub enum HistoryContent {
    /// Text blocks in input order. Attachments are excluded.
    User(Vec<String>),
    /// Saved assistant message.
    Assistant(String),
    /// Tool metadata without raw input or output.
    Tool(ToolInfo),
}

/// A persisted message or tool snapshot, never emitted by a live prompt.
#[derive(Clone, PartialEq, Eq)]
pub struct HistoryItem {
    /// Parent turn.
    pub turn_id: String,
    /// Native item ID.
    pub id: String,
    /// Visible conversation content.
    pub content: HistoryContent,
}

fn turn(value: &Value) -> Result<Option<TurnSummary>, Error> {
    Ok(Some(TurnSummary {
        id: string(&value["id"])?.into(),
        status: string(&value["status"])?.into(),
    }))
}

fn item(value: &Value) -> Result<Option<HistoryItem>, Error> {
    let data = &value["item"];
    let content = match string(&data["type"])? {
        "userMessage" => {
            let blocks = data["content"].as_array().ok_or(Error::InvalidResponse)?;
            let text = blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .map(|b| {
                    b["text"]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or(Error::InvalidResponse)
                })
                .collect::<Result<Vec<_>, _>>()?;
            if text.is_empty() {
                return Ok(None);
            }
            HistoryContent::User(text)
        }
        "agentMessage" => {
            HistoryContent::Assistant(data["text"].as_str().ok_or(Error::InvalidResponse)?.into())
        }
        _ => {
            let Some(info) = ToolInfo::parse(data) else {
                return Ok(None);
            };
            HistoryContent::Tool(info)
        }
    };
    Ok(Some(HistoryItem {
        turn_id: string(&value["turnId"])?.into(),
        id: string(&data["id"])?.into(),
        content,
    }))
}

/// Pull one page at a time. The borrow binds cursors to one connection and query.
/// Drop the reader before starting a turn or changing history.
pub struct Pages<'a, T> {
    chat: &'a mut Conversation,
    method: &'static str,
    params: Value,
    decode: fn(&Value) -> Result<Option<T>, Error>,
    seen: HashSet<String>,
    done: bool,
}

impl Conversation {
    /// Read newest turns first, without loading individual items.
    pub fn turns(&mut self, limit: u32) -> Result<Pages<'_, TurnSummary>, Error> {
        Pages::new(
            self,
            "thread/turns/list",
            limit,
            json!({"sortDirection":"desc","itemsView":"notLoaded"}),
            turn,
        )
    }

    /// Read oldest items first, optionally scoped to one turn.
    pub fn items(
        &mut self,
        turn_id: Option<&str>,
        limit: u32,
    ) -> Result<Pages<'_, HistoryItem>, Error> {
        let mut params = json!({"sortDirection":"asc"});
        if let Some(id) = turn_id {
            if id.trim().is_empty() {
                return Err(Error::Configuration);
            }
            params["turnId"] = json!(id);
        }
        Pages::new(self, "thread/items/list", limit, params, item)
    }
}

impl<'a, T> Pages<'a, T> {
    fn new(
        chat: &'a mut Conversation,
        method: &'static str,
        limit: u32,
        mut params: Value,
        decode: fn(&Value) -> Result<Option<T>, Error>,
    ) -> Result<Self, Error> {
        if limit == 0 {
            return Err(Error::Configuration);
        }
        params["limit"] = json!(limit);
        params["threadId"] = json!(chat.opened.id);
        Ok(Self {
            chat,
            method,
            params,
            decode,
            seen: HashSet::new(),
            done: false,
        })
    }

    /// None ends pagination. A page containing only hidden items yields Some(empty).
    /// On error the reader stops. Dropping an in-flight read closes the connection.
    pub async fn next_page(&mut self) -> Result<Option<Vec<T>>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        let mut wire = self.chat.wire.take().ok_or(Error::SessionClosed)?;
        let response = timeout(
            self.chat.config.limits.setup,
            wire.rpc(self.method, self.params.clone()),
        )
        .await
        .map_err(|_| Error::TimedOut)?;
        // A correlated RPC refusal leaves no unread response on the wire.
        if matches!(
            response,
            Ok(_) | Err(Error::MethodNotFound | Error::Rpc(_) | Error::Cancelled)
        ) {
            self.chat.wire = Some(wire);
        }
        let response = response?;
        if response
            .get("threadId")
            .is_some_and(|id| *id != self.params["threadId"])
        {
            return Err(Error::SessionMismatch);
        }
        let entries = response["data"].as_array().ok_or(Error::InvalidResponse)?;
        let mut visible = Vec::new();
        for entry in entries {
            if entry
                .get("threadId")
                .is_some_and(|id| *id != self.params["threadId"])
            {
                return Err(Error::SessionMismatch);
            }
            if self
                .params
                .get("turnId")
                .is_some_and(|id| *id != entry["turnId"])
            {
                return Err(Error::InvalidResponse);
            }
            if let Some(decoded) = (self.decode)(entry)? {
                visible.push(decoded);
            }
        }
        if !response["nextCursor"].is_null() {
            let cursor = string(&response["nextCursor"])?;
            if !self.seen.insert(cursor.to_owned()) {
                return Err(Error::InvalidResponse);
            }
            self.params["cursor"] = json!(cursor);
            self.done = false;
        }
        Ok(Some(visible))
    }
}
