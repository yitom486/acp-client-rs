use super::{Conversation, ToolInfo, string};
use crate::Error;
use serde_json::{Value, json};
use std::collections::HashSet;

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
    allow_legacy: bool,
    snapshot: Option<Legacy>,
    limit: usize,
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
            allow_legacy: false,
            snapshot: None,
            limit: limit as usize,
        })
    }

    /// Allow one full thread/read if the first list request rejects pagination.
    /// The frame limit still applies. Further pages use the same in-memory snapshot.
    #[must_use]
    pub fn with_legacy_fallback(mut self) -> Self {
        self.allow_legacy = true;
        self
    }

    /// None ends pagination. A page containing only hidden items yields Some(empty).
    /// On error the reader stops. Dropping an in-flight read closes the connection.
    pub async fn next_page(&mut self) -> Result<Option<Vec<T>>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        if self.snapshot.is_some() {
            return self.snapshot_page();
        }
        let fallback = self.allow_legacy && self.seen.is_empty();
        let decode = if fallback {
            first_list_result
        } else {
            super::wire::result
        };
        let response = match self
            .chat
            .read_rpc_with(self.method, self.params.clone(), decode)
            .await
        {
            Err(Error::MethodNotFound) if fallback => {
                let data = self
                    .chat
                    .read_rpc(
                        "thread/read",
                        json!({
                            "threadId":self.chat.opened.id, "includeTurns":true
                        }),
                    )
                    .await?;
                self.snapshot = Some(Legacy::new(data, self.chat, &self.params)?);
                return self.snapshot_page();
            }
            result => result?,
        };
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

    fn snapshot_page(&mut self) -> Result<Option<Vec<T>>, Error> {
        let snapshot = self.snapshot.as_mut().ok_or(Error::InvalidResponse)?;
        let mut page = Vec::new();
        for i in 0..self.limit {
            let Some(entry) = snapshot.next_entry()? else {
                return Ok((i > 0).then_some(page));
            };
            if let Some(decoded) = (self.decode)(&entry)? {
                page.push(decoded);
            }
        }
        self.done = false;
        Ok(Some(page))
    }
}

// Some servers implement the method but reject pagination for older threads.
// Validate the envelope and request ID before interpreting a provider error.
fn first_list_result(msg: Value, id: u64) -> Result<Value, Error> {
    let legacy = msg["error"]["message"].as_str().is_some_and(|message| {
        let message = message.to_ascii_lowercase();
        message.contains("only supports paginated threads")
            || message.contains("unpaginated thread")
            || message.contains("legacy thread")
    });
    match super::wire::result(msg, id) {
        Err(Error::Rpc(-32600 | -32602)) if legacy => Err(Error::MethodNotFound),
        result => result,
    }
}

// Keep a single snapshot and expand turn IDs only for the page being read.
struct Legacy {
    turns: std::vec::IntoIter<Value>,
    summaries: bool,
    turn_id: String,
    items: std::vec::IntoIter<Value>,
}

impl Legacy {
    fn new(mut data: Value, chat: &Conversation, params: &Value) -> Result<Self, Error> {
        if data
            .get("threadId")
            .is_some_and(|id| *id != params["threadId"])
        {
            return Err(Error::SessionMismatch);
        }
        let thread = if data.get("thread").is_some() {
            if data["thread"]["id"] != params["threadId"] {
                return Err(Error::SessionMismatch);
            }
            &mut data["thread"]
        } else {
            &mut data
        };
        if ["id", "threadId"]
            .iter()
            .any(|key| thread.get(*key).is_some_and(|id| *id != params["threadId"]))
            || thread.get("cwd").is_some_and(|cwd| {
                cwd.as_str().is_none_or(|path| {
                    !super::same_workspace(std::path::Path::new(path), &chat.cwd)
                })
            })
        {
            return Err(Error::SessionMismatch);
        }
        let Value::Array(mut turns) = thread
            .get_mut("turns")
            .ok_or(Error::InvalidResponse)?
            .take()
        else {
            return Err(Error::InvalidResponse);
        };
        let mut ids = HashSet::new();
        for t in &turns {
            let id = string(&t["id"])?;
            if !ids.insert(id) {
                return Err(Error::InvalidResponse);
            }
            if t.get("threadId").is_some_and(|v| *v != params["threadId"]) {
                return Err(Error::SessionMismatch);
            }
            if let Some(items) = t["items"].as_array() {
                for item in items {
                    if item
                        .get("threadId")
                        .is_some_and(|v| *v != params["threadId"])
                        || item.get("turnId").is_some_and(|v| v != id)
                    {
                        return Err(Error::SessionMismatch);
                    }
                }
            }
        }
        let summaries = params["sortDirection"] == "desc";
        if summaries {
            turns.reverse();
        }
        if let Some(id) = params.get("turnId") {
            turns.retain(|t| t["id"] == *id);
        }
        Ok(Self {
            turns: turns.into_iter(),
            summaries,
            turn_id: String::new(),
            items: Vec::new().into_iter(),
        })
    }

    fn next_entry(&mut self) -> Result<Option<Value>, Error> {
        if self.summaries {
            return Ok(self.turns.next());
        }
        loop {
            if let Some(mut item) = self.items.next() {
                if item["type"] == "userMessage" && item.get("content").is_none() {
                    item["content"] = json!([{"type":"text","text":item["text"]}]);
                }
                let mut entry = json!({"turnId":self.turn_id});
                entry["item"] = item;
                return Ok(Some(entry));
            }
            let Some(mut turn) = self.turns.next() else {
                return Ok(None);
            };
            self.turn_id = string(&turn["id"])?.into();
            let Value::Array(items) = turn["items"].take() else {
                return Err(Error::InvalidResponse);
            };
            self.items = items.into_iter();
        }
    }
}
