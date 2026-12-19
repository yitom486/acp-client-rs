//! Direct Claude Code stream-json transport.
use super::native::Output;
use crate::{Error, adapters::jsonl::Process};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

pub(super) async fn open(
    program: &Path,
    cwd: &Path,
    resume: Option<&str>,
    settings: &mut super::native::Settings,
) -> Result<(Process, String), Error> {
    let id = resume
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let flag = if resume.is_some() {
        "--resume"
    } else {
        "--session-id"
    };
    let mut args = vec![
        "--print",
        "--output-format",
        "stream-json",
        "--input-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-prompt-tool",
        "stdio",
        "--tools",
        &settings.tools.names,
        "--strict-mcp-config",
    ];
    if let Some(parent) = &settings.fork_parent {
        if resume.is_some() || parent == &id {
            return Err(Error::Configuration);
        }
        args.extend(["--resume", parent.as_str(), "--fork-session"]);
    }
    args.extend([flag, &id]);
    let env = if settings.tools.checkpoints {
        &[("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1")][..]
    } else {
        &[]
    };
    let mut process = Process::spawn_with_env(program, cwd, &args, env)?;
    let init = json!({
        "type": "control_request", "request_id": "open",
        "request": {"subtype": "initialize"}
    });
    process.send(init).await?;
    loop {
        let msg = process.read().await?;
        check_session(&msg, &id)?;
        match msg["type"].as_str() {
            Some("control_response") if msg["response"]["request_id"] == "open" => {
                if msg["response"]["subtype"] != "success" {
                    return Err(Error::Configuration);
                }
                let data = &msg["response"]["response"];
                settings.commands = command_list(&data["commands"]);
                settings.model = data["model"].as_str().map(str::to_owned);
                if let Some(models) = data["models"].as_array() {
                    let ids: Vec<_> = models
                        .iter()
                        .filter_map(|m| m["value"].as_str().or_else(|| m["id"].as_str()))
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .collect();
                    // An unrecognized wire format is not an explicit empty catalog.
                    settings.models = (models.is_empty() || !ids.is_empty()).then_some(ids);
                }
                return Ok((process, id));
            }
            Some("control_request") => decline(&mut process, &msg).await?,
            Some("system" | "rate_limit_event") => {}
            _ => return Err(Error::InvalidResponse),
        }
    }
}

pub(super) fn check_session(msg: &Value, id: &str) -> Result<(), Error> {
    if msg.get("session_id").is_some_and(|actual| actual != id) {
        return Err(Error::SessionMismatch);
    }
    Ok(())
}

pub(super) async fn decline(process: &mut Process, msg: &Value) -> Result<(), Error> {
    let id = msg["request_id"].as_str().ok_or(Error::InvalidResponse)?;

    let response = match msg["request"]["subtype"].as_str() {
        Some("can_use_tool") => json!({"behavior":"deny","message":"No host reviewer"}),
        Some("elicitation") => json!({"action":"decline"}),
        _ => {
            let error = json!({"subtype":"error","request_id":id,"error":"unsupported request"});
            return process
                .send(json!({"type":"control_response","response":error}))
                .await;
        }
    };
    let reply = json!({"subtype":"success","request_id":id,"response":response});
    process
        .send(json!({"type":"control_response","response":reply}))
        .await
}

fn command_list(data: &Value) -> Option<Vec<String>> {
    data.as_array()?
        .iter()
        .map(|entry| {
            entry["name"]
                .as_str()
                .or_else(|| entry.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn task_activity(msg: &Value) -> Option<crate::adapters::events::TaskActivity> {
    let field = |key: &str| {
        msg[key]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 1024)
            .map(str::to_owned)
    };
    let run_id = field("run_id");
    if !msg["run_id"].is_null() && run_id.is_none() {
        return None;
    }
    let subtype = msg["subtype"].as_str()?;
    let source = if subtype == "task_updated" {
        &msg["patch"]
    } else {
        msg
    };
    let status = match (subtype, source["status"].as_str()) {
        (
            "task_updated",
            Some(s @ ("pending" | "running" | "completed" | "failed" | "killed" | "paused")),
        )
        | ("task_notification", Some(s @ ("completed" | "failed" | "stopped"))) => {
            Some(s.to_owned())
        }
        ("task_started" | "task_progress", _) => None,
        ("task_updated", None) if source["is_backgrounded"].is_boolean() => None,
        _ => return None,
    };
    Some(crate::adapters::events::TaskActivity {
        task_id: field("task_id")?,
        run_id,
        tool_use_id: field("tool_use_id"),
        parent_task_id: field("parent_task_id"),
        task_type: field("task_type"),
        status,
        background: source["is_backgrounded"].as_bool(),
        progress: u64::from(subtype == "task_progress"),
    })
}

// Session notifications can arrive between a result and a control response.
pub(super) fn notification(
    msg: &Value,
    id: &str,
    commands: &mut Option<Vec<String>>,
    events: &crate::adapters::events::Events,
) -> bool {
    if msg["type"] != "system" || msg["session_id"] != id || !msg["parent_tool_use_id"].is_null() {
        return false;
    }
    match msg["subtype"].as_str() {
        Some("task_started" | "task_progress" | "task_updated" | "task_notification") => {
            if let Some(task) = task_activity(msg) {
                events.task(task);
            }
        }
        Some("commands_changed") => {
            if let Some(list) = command_list(&msg["commands"]) {
                super::native::replace_commands(commands, list, events);
            }
        }
        _ => return false,
    }
    true
}

pub(super) async fn turn(
    process: &mut Process,
    id: &str,
    out: &mut Output<impl FnMut(&str)>,
    tools: &super::NativeTools,
    commands: &mut Option<Vec<String>>,
) -> Result<(), Error> {
    let mut streamed = false;
    let mut emitted = false;
    let mut pending = Vec::<PendingReview>::new();
    loop {
        // Consume already-arrived withdrawals and terminal results before
        // accepting an answer. Removing an entry drops the host future.
        let msg = tokio::select! {
            biased;
            msg=out.next(process)=>msg?,
            (index,allow)=std::future::poll_fn(|cx|{
                for (i,r) in pending.iter_mut().enumerate(){
                    if let std::task::Poll::Ready(answer)=r.answer.as_mut().poll(cx){
                        return std::task::Poll::Ready((i,answer));
                    }
                }
                std::task::Poll::Pending
            }),if !pending.is_empty()=>{
                let review=pending.swap_remove(index);
                if allow {
                    process.send(json!({"type":"control_response","response":{
                        "subtype":"success","request_id":review.id,"response":{"behavior":"allow","updatedInput":review.message["request"]["input"]}
                    }})).await?;
                }else{decline(process,&review.message).await?;}
                out.progress();
                continue;
            }
        };
        check_session(&msg, id)?;
        if notification(&msg, id, commands, &out.events) {
            continue;
        }
        if !matches!(
            msg["type"].as_str(),
            Some("control_request" | "control_cancel_request")
        ) && !msg["parent_tool_use_id"].is_null()
        {
            continue;
        }
        match msg["type"].as_str().ok_or(Error::InvalidResponse)? {
            "control_request" => {
                let key = request_key(&msg)?;
                if pending.len() >= 32 || pending.iter().any(|r| r.id == key) {
                    return Err(Error::InvalidResponse);
                }
                if let Some(answer) = review(id, key, &msg["request"], tools) {
                    pending.push(PendingReview {
                        id: key.into(),
                        message: msg,
                        answer,
                    });
                } else {
                    decline(process, &msg).await?;
                }
            }
            "control_cancel_request" => {
                let key = request_key(&msg)?;
                pending.retain(|r| r.id != key);
            }
            "rate_limit_event"
                if matches!(
                    msg["rate_limit_info"]["status"].as_str(),
                    Some("rejected" | "allowed_warning")
                ) =>
            {
                out.notice(crate::adapters::events::Notice::Quota)
            }
            "system" if msg["subtype"] == "api_retry" && msg["session_id"] == id => {
                out.notice(crate::adapters::events::Notice::Retry)
            }
            "tool_progress" if msg["session_id"] == id => {
                let Some(key) = msg["tool_use_id"].as_str().filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let name = msg["tool_name"].as_str();
                out.events.tool(
                    key.into(),
                    name,
                    tool_kind(name),
                    false,
                    Some(crate::adapters::events::ToolCallStatus::InProgress),
                    super::ToolPayload::ClaudeProgress(&msg),
                );
            }
            "system" if msg["subtype"] == "compact_boundary" => {
                out.compacting(agent_client_protocol::v1::schema::CompactionStatus::Completed)
            }
            "system" if msg["status"] == "compacting" => {
                out.compacting(agent_client_protocol::v1::schema::CompactionStatus::InProgress)
            }
            "stream_event" => {
                let event = &msg["event"];
                if event["type"] == "message_start" {
                    streamed = false;
                }
                if event["type"] == "content_block_delta" && event["delta"]["type"] == "text_delta"
                {
                    out.text(
                        event["delta"]["text"]
                            .as_str()
                            .ok_or(Error::InvalidResponse)?,
                    )?;
                    streamed = true;
                    emitted = true;
                }
            }
            "user" | "assistant" => {
                if let Some(blocks) = msg["message"]["content"].as_array() {
                    for b in blocks {
                        use crate::adapters::events::ToolCallStatus as Status;
                        let payload = |result| super::ToolPayload::Claude {
                            block: b,
                            result,
                            message_id: msg["message"]["id"].as_str(),
                            uuid: msg["uuid"].as_str(),
                        };
                        if b["type"] == "tool_use"
                            && msg["type"] == "assistant"
                            && let Some(key) = b["id"].as_str()
                        {
                            out.events.tool(
                                key.into(),
                                b["name"].as_str(),
                                tool_kind(b["name"].as_str()),
                                true,
                                Some(Status::InProgress),
                                payload(None),
                            );
                        }
                        if b["type"] == "tool_result"
                            && msg["type"] == "user"
                            && let Some(key) = b["tool_use_id"].as_str()
                        {
                            out.events.tool(
                                key.into(),
                                None,
                                None,
                                false,
                                Some(if b["is_error"] == true {
                                    Status::Failed
                                } else {
                                    Status::Completed
                                }),
                                payload(
                                    msg.get("tool_use_result")
                                        .filter(|v| !v.is_null() && blocks.len() == 1),
                                ),
                            );
                        }
                    }
                }
                if msg["type"] == "user" {
                    continue;
                }
                if let Some(id) = msg["message"]["id"].as_str() {
                    out.events.record(|s| s.message_id = Some(id.into()));
                }
                if !streamed {
                    let blocks = msg["message"]["content"]
                        .as_array()
                        .ok_or(Error::InvalidResponse)?;
                    for block in blocks.iter().filter(|b| b["type"] == "text") {
                        out.text(block["text"].as_str().ok_or(Error::InvalidResponse)?)?;
                        emitted = true;
                    }
                }
                streamed = false;
            }
            "result" => {
                if msg["session_id"] != id {
                    return Err(Error::SessionMismatch);
                }
                if msg["subtype"] == "interrupted" || msg["interrupted"] == true {
                    return Err(Error::Cancelled);
                }
                if let Some(expected) = &out.checkpoint
                    && msg["user_message_uuid"] != *expected
                {
                    out.checkpoint = None;
                }
                out.cost_usd = msg["total_cost_usd"]
                    .as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.);
                out.usage = super::native::tokens(&msg["usage"], false);
                out.reason = match msg["subtype"].as_str() {
                    Some("error_max_turns") => super::StopReason::MaxTurnRequests,
                    Some("success") if msg["is_error"] != true => match msg["stop_reason"].as_str()
                    {
                        Some("max_tokens") => super::StopReason::MaxTokens,
                        Some("refusal") => super::StopReason::Refusal,
                        _ => super::StopReason::EndTurn,
                    },
                    _ => return Err(Error::TurnFailed),
                };
                if out.reason == super::StopReason::EndTurn
                    && !emitted
                    && let Some(text) = msg["result"].as_str()
                {
                    out.text(text)?;
                }
                return Ok(());
            }
            _ => continue,
        }
        out.progress();
    }
}

type Answer = futures_util::future::BoxFuture<'static, bool>;
struct PendingReview {
    id: String,
    message: Value,
    answer: Answer,
}
fn request_key(msg: &Value) -> Result<&str, Error> {
    msg["request_id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::InvalidResponse)
}
fn review(
    session: &str,
    request_id: &str,
    request: &Value,
    tools: &super::NativeTools,
) -> Option<Answer> {
    if request["subtype"] != "can_use_tool" || !request["input"].is_object() {
        return None;
    }
    let name = request["tool_name"].as_str().filter(|s| !s.is_empty())?;
    let configured_mcp = name
        .strip_prefix("mcp__")
        .and_then(|n| n.split_once("__"))
        .is_some_and(|(server, tool)| {
            crate::adapters::mcp::valid_tool_name(tool)
                && tools
                    .claude_servers
                    .iter()
                    .any(|s| crate::adapters::mcp::name(s) == Ok(server))
        });
    if !configured_mcp && !tools.names.split(',').any(|n| n == name) {
        return None;
    }
    Some(tools.reviewer.as_ref()?(super::ClaudeApproval {
        session_id: session.into(),
        request_id: request_id.into(),
        tool: name.into(),
        input: request["input"].clone(),
    }))
}

fn tool_kind(name: Option<&str>) -> Option<crate::adapters::events::ToolKind> {
    use crate::adapters::events::ToolKind;
    match name? {
        "Read" => Some(ToolKind::Read),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => Some(ToolKind::Edit),
        "Bash" | "PowerShell" => Some(ToolKind::Execute),
        "Grep" | "Glob" | "WebSearch" => Some(ToolKind::Search),
        "WebFetch" => Some(ToolKind::Fetch),
        "EnterPlanMode" | "ExitPlanMode" => Some(ToolKind::SwitchMode),
        _ => None,
    }
}
