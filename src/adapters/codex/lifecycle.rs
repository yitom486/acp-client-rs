use super::{Config, Conversation, Wire, account::inspect, string, verify_settings, wire};
use crate::{
    Error,
    adapters::sessions::{self, SessionPage, SessionSummary},
};
use serde_json::{Value, json};
use std::path::Path;
use tokio::time::timeout;

/// Read one page of interactive threads in this exact workspace without creating a thread.
pub async fn list_sessions(
    config: &Config,
    cwd: &Path,
    archived: bool,
    cursor: Option<&str>,
) -> Result<SessionPage, Error> {
    sessions::validate(cwd, cursor)?;
    inspect(config, cwd, async |wire, _| {
        list_on(wire, cwd, archived, cursor).await
    })
    .await
}

/// Unarchive a saved thread in this workspace. Never resume or create a thread.
pub async fn unarchive(config: &Config, cwd: &Path, id: &str) -> Result<(), Error> {
    if id.trim().is_empty() {
        return Err(Error::EmptySessionId);
    }
    inspect(config, cwd, async |wire, _| {
        sessions::require_archived(async |cursor| {
            let page = list_on(wire, cwd, true, cursor.as_deref()).await?;
            Ok((page.sessions.iter().any(|s| s.id == id), page.next_cursor))
        })
        .await?;
        let reply = wire.rpc("thread/unarchive", json!({"threadId":id})).await?;
        let thread = &reply["thread"];
        if string(&thread["id"])? != id
            || !super::same_workspace(Path::new(string(&thread["cwd"])?), cwd)
        {
            return Err(Error::SessionMismatch);
        }
        Ok(())
    })
    .await
}

pub(super) async fn list_on(
    wire: &mut Wire,
    cwd: &Path,
    archived: bool,
    cursor: Option<&str>,
) -> Result<SessionPage, Error> {
    let path = cwd.to_str().ok_or(Error::Configuration)?;
    let page = wire
        .rpc(
            "thread/list",
            json!({"cwd":path,"archived":archived,"cursor":cursor,"limit":50}),
        )
        .await?;
    let mut sessions = vec![];
    for row in page["data"].as_array().ok_or(Error::InvalidResponse)? {
        if !super::same_workspace(Path::new(string(&row["cwd"])?), cwd) {
            return Err(Error::InvalidResponse);
        }
        let title = match &row["name"] {
            Value::Null => None,
            Value::String(title) => Some(title.clone()),
            _ => return Err(Error::InvalidResponse),
        };
        sessions.push(SessionSummary {
            id: string(&row["id"])?.into(),
            title,
        });
    }
    let next_cursor = match &page["nextCursor"] {
        Value::Null => None,
        v => Some(string(v)?.to_string()),
    };
    sessions::validate_page(
        sessions.iter().map(|s| s.id.as_str()),
        next_cursor.as_deref(),
        cursor,
    )?;
    Ok(SessionPage {
        sessions,
        next_cursor,
    })
}

impl Conversation {
    /// Fork immediately before a saved turn, leaving the original thread unchanged.
    /// App Server accepts an inclusive lastTurnId. A first turn has no predecessor
    /// and returns MethodNotFound instead of silently forking at the current tip.
    pub async fn fork_before(&mut self, turn_id: &str) -> Result<String, Error> {
        if turn_id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        let mut found = false;
        let previous = self
            .find_turn(50, |id| {
                let take = found;
                found = id == turn_id;
                take
            })
            .await?
            .ok_or(if found {
                Error::MethodNotFound
            } else {
                Error::ResourceNotFound
            })?;
        self.fork(Some(&previous.id)).await
    }

    /// Preview the first turn that reverting the latest count saved turns would remove.
    /// Pass the returned ID to revert_before only after confirming the boundary.
    /// The preview does not lock history against other clients.
    pub async fn rewind_target(&mut self, count: u32) -> Result<String, Error> {
        if count == 0 {
            return Err(Error::Configuration);
        }
        let mut remaining = count;
        self.find_turn(count.min(100), |_| {
            remaining -= 1;
            remaining == 0
        })
        .await?
        .map(|turn| turn.id)
        .ok_or(Error::ResourceNotFound)
    }

    /// Look up a native turn ID in this thread's paginated history. No prompt
    /// or legacy full-thread read is sent. Absence never proves non-execution.
    pub async fn saved_turn(&mut self, turn_id: &str) -> Result<Option<super::TurnSummary>, Error> {
        if turn_id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        self.find_turn(50, |id| id == turn_id).await
    }

    async fn find_turn(
        &mut self,
        limit: u32,
        mut matches: impl FnMut(&str) -> bool,
    ) -> Result<Option<super::TurnSummary>, Error> {
        timeout(self.config.limits.setup, async {
            let mut pages = self.turns(limit)?;
            let mut seen = std::collections::HashSet::new();
            while let Some(page) = pages.next_page().await? {
                let mut found = None;
                for turn in page {
                    if !seen.insert(turn.id.clone()) {
                        return Err(Error::InvalidResponse);
                    }
                    if found.is_none() && matches(&turn.id) {
                        found = Some(turn);
                    }
                }
                if found.is_some() {
                    return Ok(found);
                }
            }
            Ok(None)
        })
        .await
        .map_err(|_| Error::TimedOut)?
    }

    /// Create a persistent branch through the specified turn (inclusive) or the tip.
    /// Continue on the parent. Open the returned ID with RestoreOnly to use the branch.
    pub async fn fork(&mut self, last_turn_id: Option<&str>) -> Result<String, Error> {
        let mut params = self.config.thread_params(&self.cwd)?;
        params["threadId"] = json!(self.opened.id);
        params["ephemeral"] = json!(false);
        params["excludeTurns"] = json!(true);
        params["model"] = json!(self.model);
        if let Some(turn) = last_turn_id {
            if turn.trim().is_empty() {
                return Err(Error::Configuration);
            }
            params["lastTurnId"] = json!(turn);
        }
        let result = self.read_rpc("thread/fork", params.clone()).await?;
        let thread = &result["thread"];
        let id = string(&thread["id"])?;
        if id == self.opened.id
            || thread["forkedFromId"] != self.opened.id
            || !super::same_workspace(Path::new(string(&thread["cwd"])?), &self.cwd)
        {
            return Err(Error::SessionMismatch);
        }
        verify_settings(&params, &result)?;
        Ok(id.into())
    }

    /// Unsubscribe this client. Saved history remains available.
    pub async fn close(&mut self) -> Result<(), Error> {
        self.end("thread/unsubscribe").await
    }
    /// Explicitly archive this thread and end the local connection.
    pub async fn archive(&mut self) -> Result<(), Error> {
        self.end("thread/archive").await
    }
    /// Explicitly delete this thread. May be irreversible. Never substitutes archive.
    pub async fn delete(&mut self) -> Result<(), Error> {
        self.end("thread/delete").await
    }

    async fn end(&mut self, method: &str) -> Result<(), Error> {
        let mut wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let reply = timeout(
            self.config.limits.setup,
            wire.rpc(method, json!({"threadId":self.opened.id})),
        )
        .await
        .map_err(|_| Error::TimedOut)?;
        if sessions::refused(&reply) {
            self.wire = Some(wire);
            return reply.map(drop);
        }
        let closed = wire.close().await;
        let result = reply?;
        if !result.is_object()
            || (method == "thread/unsubscribe"
                && !matches!(
                    result["status"].as_str(),
                    Some("unsubscribed" | "notSubscribed" | "notLoaded")
                ))
        {
            return Err(Error::InvalidResponse);
        }
        self.ended = true;
        closed
    }

    /// Compact the active thread and wait for the confirmed compaction turn ID.
    /// Timeout or abandoned operation invalidates the connection. Do not retry blindly.
    pub async fn compact(&mut self) -> Result<String, Error> {
        let mut wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let outcome = timeout(self.config.limits.turn, compact(&mut wire, &self.opened.id))
            .await
            .map_err(|_| Error::TimedOut)?;
        if matches!(
            outcome,
            Ok(_)
                | Err(Error::TurnFailed | Error::MethodNotFound | Error::Rpc(_) | Error::Cancelled)
        ) {
            self.wire = Some(wire);
        }
        self.usage = Default::default();
        outcome
    }
}

async fn compact(wire: &mut Wire, thread: &str) -> Result<String, Error> {
    let id = wire
        .request("thread/compact/start", json!({"threadId":thread}))
        .await?;
    let mut ack = false;
    let mut turn = None;
    let mut completed = false;
    let mut terminal = None;
    while !ack || terminal.is_none() {
        let msg = wire.read().await?;
        let p = &msg["params"];
        if msg.get("method").is_none() {
            if ack || !wire::result(msg, id)?.is_object() {
                return Err(Error::InvalidResponse);
            }
            ack = true;
        } else if msg.get("id").is_some() {
            wire.send(wire::declined(&msg)).await?;
        } else if p["threadId"] == thread {
            match msg["method"].as_str() {
                Some("turn/started") if turn.is_none() => {
                    turn = Some(string(&p["turn"]["id"])?.to_owned())
                }
                Some("item/completed")
                    if turn.is_some()
                        && p["turnId"].as_str() == turn.as_deref()
                        && p["item"]["type"] == "contextCompaction" =>
                {
                    completed = true
                }
                Some("turn/completed")
                    if turn.is_some() && p["turn"]["id"].as_str() == turn.as_deref() =>
                {
                    terminal = Some(match p["turn"]["status"].as_str() {
                        Some("completed") if completed => Ok(()),
                        Some("interrupted") => Err(Error::Cancelled),
                        Some("failed") => Err(Error::TurnFailed),
                        _ => Err(Error::InvalidResponse),
                    });
                }
                _ => {}
            }
        }
    }
    terminal.ok_or(Error::InvalidResponse)??;
    turn.ok_or(Error::InvalidResponse)
}
