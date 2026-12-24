use super::{Conversation, ToolEvent, Wire, requests::Requests, string, wire};
use crate::adapters::events::{Delivery, Events, Outcome, SessionEvent};
use crate::{Error, adapters::limits::Idle, prompt::ContentBlock};
use futures_util::FutureExt;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    future::{Future, pending},
};
use tokio::time::{Instant, timeout_at};

impl Conversation {
    /// Stream assistant text in order. Returns the completed native turn ID.
    /// Keep the sink nonblocking. An abandoned turn invalidates its thread.
    pub async fn prompt(&mut self, text: &str, emit: impl FnMut(&str)) -> Result<String, Error> {
        self.prompt_until(text, pending(), emit).await
    }

    /// Interrupt on cancellation, deadline or output overflow. The connection
    /// is only reused after a matching terminal event and interrupt response.
    pub async fn prompt_until(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        self.prompt_blocks_until(vec![text.to_owned().into()], cancel, emit)
            .await
    }

    /// Send one ordered prompt, including text. No extra text is prepended.
    pub async fn prompt_blocks(
        &mut self,
        blocks: Vec<ContentBlock>,
        emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        self.prompt_blocks_until(blocks, pending(), emit).await
    }

    /// As prompt_until, with all input blocks validated before the turn starts.
    pub async fn prompt_blocks_until(
        &mut self,
        blocks: Vec<ContentBlock>,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        self.run_turn(blocks, None, cancel, emit).await
    }
    /// Start a text turn accepting additional input via a fresh steering channel.
    /// Poll the sender concurrently, for example with tokio::join!.
    pub async fn prompt_steerable(
        &mut self,
        text: &str,
        receiver: super::SteeringReceiver,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        self.run_turn(vec![text.to_owned().into()], Some(receiver), cancel, emit)
            .await
    }
    /// Start ordered multimodal input with a turn-local steering receiver.
    pub async fn prompt_blocks_steerable(
        &mut self,
        blocks: Vec<ContentBlock>,
        receiver: super::SteeringReceiver,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        self.run_turn(blocks, Some(receiver), cancel, emit).await
    }
    async fn run_turn(
        &mut self,
        blocks: Vec<ContentBlock>,
        receiver: Option<super::SteeringReceiver>,
        cancel: impl Future<Output = ()>,
        mut emit: impl FnMut(&str),
    ) -> Result<String, Error> {
        crate::prompt::validate(&blocks)?;
        let mut cancel = std::pin::pin!(cancel);
        if cancel.as_mut().now_or_never().is_some() {
            return Err(Error::Cancelled);
        }
        let limits = self.config.limits;
        if limits.turn.is_zero() {
            return Err(Error::TimedOut);
        }
        let deadline = Instant::now() + limits.turn;
        let input = tokio::select! {
            biased;
            _ = &mut cancel => return Err(Error::Cancelled),
            result = timeout_at(deadline, async {
                self.ensure_mcp().await?;
                self.native_input(blocks).await
            }) => result.map_err(|_| Error::TimedOut)??,
        };
        // No catalog RPCs may be interleaved with a live turn's replies.
        let caps = if receiver.is_some() {
            self.cached_input_modalities()?
        } else {
            Default::default()
        };
        let thread = &self.opened.id;
        let mut params = json!({"threadId":thread,"approvalPolicy":self.config.approval.as_str()});
        params["input"] = input;
        if let Some(mode) = self.config.collaboration_mode {
            let mode = match mode {
                super::CollaborationMode::Plan => "plan",
                super::CollaborationMode::Default => "default",
            };
            params["collaborationMode"] = json!({
                "mode":mode,
                "settings":{"model":self.model,"reasoning_effort":self.config.effort,"developer_instructions":null}
            });
        } else {
            if let Some(model) = &self.config.model {
                params["model"] = json!(model);
            }
            if let Some(effort) = &self.config.effort {
                params["effort"] = json!(effort);
            }
        }
        let request = self
            .wire
            .as_mut()
            .ok_or(Error::SessionClosed)?
            .prepare("turn/start", params)?;
        if cancel.as_mut().now_or_never().is_some() {
            return Err(Error::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(Error::TimedOut);
        }
        let mut wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let mut idle = Idle::new(limits.idle);
        let signal = async {
            tokio::select! {
                biased;
                _ = &mut cancel => Error::Cancelled,
                _ = tokio::time::sleep_until(deadline) => Error::TimedOut,
            }
        };
        tokio::pin!(signal);
        let stopping = |reason| (reason, Instant::now() + limits.cancel_grace);

        // A cancellation can race the server assigning the turn ID. Keep
        // reading the original response within grace, never send a second start.
        let mut early = VecDeque::new();
        let mut stop = None;
        let turn = {
            let start = begin(&mut wire, request, thread, &mut early, &self.events);
            tokio::pin!(start);
            let stop_before_id = async {
                tokio::select! {
                    biased;
                    reason = &mut signal => reason,
                    _ = idle.expired() => Error::IdleTimedOut,
                }
            };
            tokio::select! {
                biased;
                result = &mut start => result?,
                reason = stop_before_id => {
                    let (reason,end)=stopping(reason);
                    stop=Some((reason,end));
                    timeout_at(end, start).await
                        .map_err(|_| Error::CancelUnconfirmed)?
                        .map_err(|_| Error::CancelUnconfirmed)?
                }
            }
        };
        idle.reset();
        self.events.record(|s| {
            s.turn_id = Some(turn.clone());
            s.accepted = true;
        });
        self.usage.begin();
        let mut output = Output {
            remaining: limits.text_bytes,
            items: HashMap::new(),
        };
        let mut requests = Requests::default();
        let mut inbox = super::steer::Inbox::new(receiver, caps);
        while stop.is_none() {
            let reviewing = requests.waiting();
            let msg = tokio::select! {
                biased;
                reason = &mut signal => {
                    stop = Some(stopping(reason));
                    break;
                }
                _ = idle.expired(), if !reviewing => {
                    stop = Some(stopping(Error::IdleTimedOut));
                    break;
                }
                event = async {
                    match early.pop_front() {
                        Some(msg) => Ok(msg),
                        None => wire.read().await,
                    }
                } => event?,
                (reply, waited) = requests.ready() => {
                    timeout_at(deadline, wire.send(reply)).await.map_err(|_|Error::TimedOut)??;
                    if waited { idle.reset(); }
                    continue;
                }
                instruction=inbox.next()=>{
                    timeout_at(deadline,inbox.send(&mut wire,thread,&turn,instruction)).await.map_err(|_|Error::TimedOut)??;
                    continue;
                }
            };
            if msg.get("method").is_none() {
                inbox.reply(msg, &turn)?;
                continue;
            }
            let method = string(&msg["method"])?;
            let params = &msg["params"];
            let matches = params["threadId"] == *thread && params["turnId"] == turn;
            if matches {
                self.config
                    .detail(&self.events, thread, &turn, method, &msg);
            }
            if msg.get("id").is_some() {
                requests.add(&self.config, msg, thread, &turn)?;
            } else if method == "serverRequest/resolved" && params["threadId"] == *thread {
                if requests.resolve(&params["requestId"]) {
                    idle.reset();
                }
            } else if let Some(status) = terminal(&msg, thread, &turn) {
                self.events.record(|s| {
                    s.outcome = match status {
                        "completed" => Outcome::Completed,
                        "interrupted" => Outcome::Cancelled,
                        "failed" => Outcome::Failed,
                        _ => Outcome::Unknown,
                    }
                });
                drop(requests);
                let until = deadline.min(Instant::now() + limits.cancel_grace);
                timeout_at(until, inbox.drain(&mut wire, &turn))
                    .await
                    .map_err(|_| Error::TimedOut)??;
                self.wire = Some(wire);
                if status != "completed" {
                    self.usage = super::usage::Meter::default();
                }
                return match status {
                    "completed" => Ok(turn.clone()),
                    "interrupted" => Err(Error::Cancelled),
                    "failed" => Err(Error::TurnFailed),
                    _ => {
                        self.wire = None;
                        Err(Error::InvalidResponse)
                    }
                };
            } else if method == "error"
                && params["willRetry"] == true
                && (matches || (params["threadId"] == *thread && params["turnId"].is_null()))
            {
                output.items.clear();
                self.events
                    .publish(SessionEvent::Notice(crate::adapters::events::Notice::Retry));
            } else if matches {
                if method.starts_with("item/")
                    || matches!(
                        method,
                        "thread/tokenUsage/updated" | "turn/plan/updated" | "turn/diff/updated"
                    )
                {
                    self.events.record(|s| {
                        s.running = true;
                        if method == "item/agentMessage/delta"
                            && let Some(id) = params["itemId"].as_str()
                        {
                            s.message_id = Some(id.to_owned());
                        }
                    });
                    idle.reset();
                }
                if method == "turn/plan/updated"
                    && let Some(plan) = plan_update(params)
                {
                    self.events
                        .update(|| agent_client_protocol::v1::schema::SessionUpdate::Plan(plan));
                }
                if method == "thread/tokenUsage/updated" {
                    self.usage.update(&params["tokenUsage"]);
                    self.events.publish(SessionEvent::TokenUsageChanged);
                }
                if let Some(event) = ToolEvent::parse(method, params)? {
                    super::events::observe_children(thread, method, &params["item"], &self.events);
                    let (name, kind, start) = match &event.activity {
                        super::ToolActivity::Started(info) => (
                            Some(info.tool.as_deref().unwrap_or(&info.kind)),
                            info.acp_kind(),
                            true,
                        ),
                        super::ToolActivity::Completed(info) => (
                            Some(info.tool.as_deref().unwrap_or(&info.kind)),
                            info.acp_kind(),
                            false,
                        ),
                        _ => (None, None, false),
                    };
                    self.events.tool(
                        event.item_id.clone(),
                        name,
                        kind,
                        start,
                        event.status(),
                        #[cfg(feature = "runtimes")]
                        crate::adapters::runtime::ToolPayload::Codex {
                            event: &event,
                            item: params.get("item").filter(|item| {
                                matches!(method, "item/started" | "item/completed")
                                    && item["type"] != "collabAgentToolCall"
                            }),
                        },
                    );
                    if method == "item/completed"
                        && params["item"]["type"] == "commandExecution"
                        && let Some(code) = params["item"]["exitCode"]
                            .as_i64()
                            .and_then(|n| i32::try_from(n).ok())
                    {
                        self.events.publish(SessionEvent::ShellExit {
                            id: event.item_id.clone(),
                            code,
                        });
                    }
                    if let Some(sink) = &self.config.events {
                        sink(event);
                    }
                }
                match output.push(method, params, &mut |text: &str| {
                    emit(text);
                    self.events.text(text);
                }) {
                    Ok(()) => (),
                    Err(Error::OutputLimit) => stop = Some(stopping(Error::OutputLimit)),
                    Err(e) => return Err(e),
                }
            }
        }
        drop(requests);
        let (reason, end) = stop.ok_or(Error::InvalidResponse)?;
        if !matches!(
            timeout_at(
                end,
                interrupt(&mut wire, thread, &turn, &mut inbox, &self.events)
            )
            .await,
            Ok(Ok(()))
        ) {
            return Err(Error::CancelUnconfirmed);
        }
        self.usage = super::usage::Meter::default();
        self.events.record(|s| s.outcome = Outcome::Cancelled);
        self.wire = Some(wire);
        Err(reason)
    }
}

async fn begin(
    wire: &mut Wire,
    request: wire::Request,
    thread: &str,
    early: &mut VecDeque<Value>,
    events: &Events,
) -> Result<String, Error> {
    events.record(|s| {
        s.request_id = Some(request.id.to_string());
        s.delivery = Delivery::Attempted;
    });
    let id = wire.send_request(request).await?;
    events.record(|s| s.delivery = Delivery::Written);
    let mut budget = wire::MAX_FRAME;
    loop {
        let msg = wire.read().await?;
        if msg.get("method").is_none() {
            let result = wire::result(msg, id).inspect_err(|e| {
                if matches!(e, Error::MethodNotFound | Error::Rpc(-32600 | -32602)) {
                    events.record(|s| s.outcome = Outcome::Rejected);
                }
            })?;
            return Ok(string(&result["turn"]["id"])?.to_owned());
        }
        if msg.get("id").is_some() {
            wire.send(wire::declined(&msg)).await?;
        } else if msg["params"]["threadId"] == thread
            && matches!(
                msg["method"].as_str(),
                Some(
                    "thread/tokenUsage/updated"
                        | "turn/plan/updated"
                        | "turn/diff/updated"
                        | "item/reasoning/summaryTextDelta"
                        | "item/agentMessage/delta"
                        | "item/started"
                        | "item/completed"
                        | "item/mcpToolCall/progress"
                        | "item/commandExecution/outputDelta"
                        | "item/fileChange/outputDelta"
                        | "item/fileChange/patchUpdated"
                        | "error"
                        | "turn/completed"
                )
            )
        {
            budget = budget
                .checked_sub(msg.to_string().len())
                .ok_or(Error::OutputLimit)?;
            if early.len() >= 256 {
                return Err(Error::OutputLimit);
            }
            early.push_back(msg);
        }
    }
}

fn terminal<'a>(msg: &'a Value, thread: &str, turn: &str) -> Option<&'a str> {
    let p = &msg["params"];
    (msg["method"] == "turn/completed" && p["threadId"] == thread && p["turn"]["id"] == turn)
        .then(|| p["turn"]["status"].as_str().unwrap_or_default())
}

async fn interrupt(
    wire: &mut Wire,
    thread: &str,
    turn: &str,
    inbox: &mut super::steer::Inbox,
    events: &Events,
) -> Result<(), Error> {
    let id = wire
        .request("turn/interrupt", json!({"threadId":thread,"turnId":turn}))
        .await?;
    let (mut ack, mut ended) = (false, false);
    while !ack || !ended || inbox.waiting() {
        let msg = wire.read().await?;
        if msg.get("method").is_none() {
            if msg["id"] == id {
                wire::result(msg, id)?;
                ack = true;
            } else {
                inbox.reply(msg, turn)?;
            }
        } else if msg.get("id").is_some() {
            wire.send(wire::declined(&msg)).await?;
        } else if let Some(status) = terminal(&msg, thread, turn) {
            if status != "interrupted" {
                events.record(|s| {
                    s.outcome = match status {
                        "completed" => Outcome::Completed,
                        "failed" => Outcome::Failed,
                        _ => Outcome::CancelUnconfirmed,
                    }
                });
                return Err(Error::CancelUnconfirmed);
            }
            ended = true;
        }
    }
    Ok(())
}

struct Output {
    remaining: usize,
    items: HashMap<String, String>,
}

impl Output {
    fn push(
        &mut self,
        method: &str,
        params: &Value,
        emit: &mut impl FnMut(&str),
    ) -> Result<(), Error> {
        let item = &params["item"];
        let (id, text, complete) = match method {
            "item/agentMessage/delta" => (string(&params["itemId"])?, &params["delta"], false),
            "item/completed" if item["type"] == "agentMessage" => {
                (string(&item["id"])?, &item["text"], true)
            }
            _ => return Ok(()),
        };
        let mut part = text.as_str().ok_or(Error::InvalidResponse)?;
        if complete && let Some(seen) = self.items.remove(id) {
            part = part.strip_prefix(&seen).ok_or(Error::InvalidResponse)?;
        }
        if !part.is_empty() {
            self.remaining = self
                .remaining
                .checked_sub(part.len())
                .ok_or(Error::OutputLimit)?;
            if !complete {
                if id.len() > 1024 || (self.items.len() >= 256 && !self.items.contains_key(id)) {
                    return Err(Error::OutputLimit);
                }
                self.items.entry(id.to_owned()).or_default().push_str(part);
            }
            emit(part);
        }
        Ok(())
    }
}

fn plan_update(params: &serde_json::Value) -> Option<agent_client_protocol::v1::schema::Plan> {
    use agent_client_protocol::v1::schema::{Plan, PlanEntry, PlanEntryPriority, PlanEntryStatus};
    let entries = params["plan"]
        .as_array()?
        .iter()
        .map(|entry| {
            let status = match entry["status"].as_str()? {
                "pending" => PlanEntryStatus::Pending,
                "inProgress" | "in_progress" => PlanEntryStatus::InProgress,
                "completed" => PlanEntryStatus::Completed,
                _ => return None,
            };
            Some(PlanEntry::new(
                entry["step"].as_str()?,
                PlanEntryPriority::Medium,
                status,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Plan::new(entries))
}
