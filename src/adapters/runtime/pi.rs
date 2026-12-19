//! Pi JSONL RPC. Wait for session settlement, including automatic retries.
use super::native::Output;
use crate::{Error, adapters::jsonl::Process};
use serde_json::{Value, json};
use std::path::Path;

pub(super) async fn open(
    program: &Path,
    cwd: &Path,
    resume: Option<&str>,
    settings: &mut super::native::Settings,
) -> Result<(Process, String), Error> {
    let mut args = vec!["--mode", "rpc"];
    if settings.tools.names.is_empty() {
        args.push("--no-tools");
    } else {
        args.extend(["--tools", settings.tools.names.as_str()]);
    }
    let mut env = Vec::new();
    if let Some(dir) = settings.tools.pi_agent_dir.as_deref() {
        args.extend(["--no-extensions", "-e", "builtin:mcp", "--no-approve"]);
        env.push(("PI_CODING_AGENT_DIR", dir));
    } else {
        args.extend(["--no-extensions", "--no-mcp", "--no-approve"]);
    }
    if let Some(id) = resume {
        args.extend(["--session", id]);
    }
    let mut process = Process::spawn_with_env(program, cwd, &args, &env)?;
    process
        .send(json!({"id":"open","type":"get_state"}))
        .await?;
    let msg = process.read().await?;
    let state = pi_response(&msg, "open", "get_state")?;
    if state["isStreaming"] == true || state["isCompacting"] == true {
        return Err(Error::InvalidResponse);
    }
    let id = state["sessionId"].as_str().ok_or(Error::InvalidResponse)?;
    if id.len() != 36 || uuid::Uuid::try_parse(id).is_err() {
        return Err(Error::InvalidResponse);
    }
    settings.thinking = state["thinkingLevel"].as_str().map(str::to_owned);
    settings.image = image_support(&state["model"]);
    settings.model = model_id(&state["model"]);
    Ok((process, id.to_owned()))
}

pub(super) fn image_support(model: &Value) -> Option<bool> {
    let input = model["input"].as_array()?;
    (!input.is_empty() && input.iter().all(Value::is_string))
        .then(|| input.iter().any(|v| v == "image"))
}

pub(super) fn model_id(model: &Value) -> Option<String> {
    let provider = model["provider"].as_str()?;
    let id = model["id"].as_str()?;
    if provider.is_empty() || id.is_empty() || provider.contains('/') {
        return None;
    }
    Some(format!("{provider}/{id}"))
}
pub(super) fn pi_response<'a>(msg: &'a Value, id: &str, command: &str) -> Result<&'a Value, Error> {
    if msg["type"] != "response" || msg["id"] != id || msg["command"] != command {
        return Err(Error::InvalidResponse);
    }
    match msg["success"].as_bool() {
        Some(true) => Ok(&msg["data"]),
        Some(false) => Err(Error::TurnFailed),
        None => Err(Error::InvalidResponse),
    }
}

pub(super) async fn turn(
    process: &mut Process,
    request: &str,
    out: &mut Output<impl FnMut(&str)>,
    mut steering: Option<crate::adapters::codex::SteeringReceiver>,
) -> Result<(), Error> {
    let mut accepted = false;
    let mut settled = false;
    let mut failed = false;
    let mut complete_usage = true;
    let mut serial = 0u64;
    let mut outstanding: Option<(String, tokio::sync::oneshot::Sender<Result<(), Error>>)> = None;
    while !accepted || !settled || outstanding.is_some() {
        let msg = tokio::select! {
            biased;
            msg=out.next(process)=>msg?,
            (blocks,reply)=async {steering.as_mut().unwrap().instruction().await},if steering.is_some() && accepted && !settled && outstanding.is_none()=>{
                serial+=1;
                let id=format!("steer-{request}-{serial}");
                let frame = match super::native::InputFrame::PiSteer(&id).encode(blocks) {
                    Ok(frame) => frame,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        continue;
                    }
                };
                match process.send(frame).await{
                    Ok(())=>outstanding=Some((id,reply)),
                    Err(Error::InputLimit)=>{let _=reply.send(Err(Error::InputLimit));}
                    Err(e)=>return Err(e),
                }
                continue;
            }
        };
        match msg["type"].as_str().ok_or(Error::InvalidResponse)? {
            "auto_retry_start" => out.notice(crate::adapters::events::Notice::Retry),
            "auto_compaction_start" => {
                out.compacting(agent_client_protocol::v1::schema::CompactionStatus::InProgress)
            }
            "auto_compaction_end" => {
                use agent_client_protocol::v1::schema::CompactionStatus;
                out.compacting(if msg["aborted"] == true {
                    CompactionStatus::Cancelled
                } else if msg["error"].is_string() || msg["errorMessage"].is_string() {
                    CompactionStatus::Failed
                } else {
                    CompactionStatus::Completed
                });
            }
            "response" if outstanding.is_some() => {
                let (id, reply) = outstanding.take().unwrap();
                let result = pi_response(&msg, &id, "steer").map(|_| ());
                let invalid = result == Err(Error::InvalidResponse);
                let _ = reply.send(result);
                if invalid {
                    return Err(Error::InvalidResponse);
                }
            }
            "response" => {
                if accepted {
                    return Err(Error::InvalidResponse);
                }
                let data = pi_response(&msg, request, "prompt").inspect_err(|err| {
                    if *err == Error::TurnFailed {
                        out.events
                            .record(|s| s.outcome = crate::adapters::events::Outcome::Rejected);
                    }
                })?;
                match data["disposition"].as_str() {
                    Some("handled") => {
                        out.events.record(|s| s.accepted = true);
                        return Ok(());
                    }
                    Some("started") => {
                        out.events.record(|s| {
                            s.accepted = true;
                            s.running = true;
                        });
                        accepted = true;
                    }
                    Some("queued") => {
                        out.events.record(|s| s.queued = true);
                        return Err(Error::InvalidResponse);
                    }
                    _ => return Err(Error::InvalidResponse),
                }
            }
            "message_update" => {
                let event = &msg["assistantMessageEvent"];
                if event["type"] == "text_delta" {
                    out.text(event["delta"].as_str().ok_or(Error::InvalidResponse)?)?;
                }
            }
            "message_end" if msg["message"]["role"] == "assistant" => {
                if let Some(id) = msg["message"]["id"].as_str() {
                    out.events.record(|s| s.message_id = Some(id.into()));
                }
                let step = super::native::tokens(&msg["message"]["usage"], true);
                if complete_usage {
                    out.usage = match (out.usage.take(), step) {
                        (None, step) => step,
                        (Some(a), Some(b)) => sum(a, b),
                        _ => None,
                    };
                    complete_usage = out.usage.is_some();
                }
                out.reason = if msg["message"]["stopReason"] == "length" {
                    super::StopReason::MaxTokens
                } else {
                    super::StopReason::EndTurn
                };
                failed = matches!(
                    msg["message"]["stopReason"].as_str(),
                    Some("error" | "aborted")
                );
            }
            "agent_settled" => {
                if msg["aborted"].as_bool().ok_or(Error::InvalidResponse)? {
                    return Err(Error::Cancelled);
                }
                settled = true;
            }
            "tool_execution_start" | "tool_execution_update" | "tool_execution_end" => {
                let id = msg["toolCallId"]
                    .as_str()
                    .filter(|id| !id.trim().is_empty())
                    .ok_or(Error::InvalidResponse)?;
                let start = msg["type"] == "tool_execution_start";
                use crate::adapters::events::ToolCallStatus as Status;
                let status = if msg["type"] == "tool_execution_end" {
                    msg["isError"].as_bool().map(|failed| {
                        if failed {
                            Status::Failed
                        } else {
                            Status::Completed
                        }
                    })
                } else {
                    Some(Status::InProgress)
                };
                use crate::adapters::events::ToolKind;
                let name = msg["toolName"].as_str();
                let kind = match name {
                    Some("read" | "ls") => Some(ToolKind::Read),
                    Some("edit" | "write") => Some(ToolKind::Edit),
                    Some("bash") => Some(ToolKind::Execute),
                    Some("grep" | "find") => Some(ToolKind::Search),
                    _ => None,
                };
                out.events.tool(
                    id.into(),
                    name,
                    kind,
                    start,
                    status,
                    super::ToolPayload::Pi(&msg),
                );
            }
            "extension_ui_request" => {
                let id = msg["id"].as_str().ok_or(Error::InvalidResponse)?;
                process
                    .send(json!({"type":"extension_ui_response","id":id,"cancelled":true}))
                    .await?;
            }
            "agent_start" | "agent_end" | "turn_start" | "turn_end" | "message_start" => {}
            _ => continue,
        }
        out.progress();
    }
    if failed {
        Err(Error::TurnFailed)
    } else {
        Ok(())
    }
}

use agent_client_protocol::v1::schema::Usage;
fn sum(a: Usage, b: Usage) -> Option<Usage> {
    let add = |x: Option<u64>, y: Option<u64>| x?.checked_add(y?);
    Some(
        Usage::new(
            a.total_tokens.checked_add(b.total_tokens)?,
            a.input_tokens.checked_add(b.input_tokens)?,
            a.output_tokens.checked_add(b.output_tokens)?,
        )
        .cached_read_tokens(add(a.cached_read_tokens, b.cached_read_tokens))
        .cached_write_tokens(add(a.cached_write_tokens, b.cached_write_tokens)),
    )
}
