//! CLI-native sessions. One process owns one session and one active turn.
use super::{Launch, Protocol, claude, pi};
use crate::{
    Capabilities, Error, OpenMode, OpenedSession,
    adapters::{
        jsonl::Process,
        limits::{Idle, Limits},
    },
    open_session,
    ports::{Request, SessionBackend},
};
use crate::{adapters::events::Events, prompt::ContentBlock};
use agent_client_protocol::v1::schema::{CompactionStatus, StopReason, Usage};
use serde_json::{Value, json};
use std::path::Path;
use tokio::time::timeout;
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Settings {
    pub tools: super::NativeTools,
    pub fork_parent: Option<String>,
    pub commands: Option<Vec<String>>,
    pub thinking: Option<String>,
    pub image: Option<bool>,
    pub model: Option<String>,
    pub models: Option<Vec<String>>,
}

pub(super) fn replace_commands(
    current: &mut Option<Vec<String>>,
    commands: Vec<String>,
    events: &Events,
) {
    if current.as_ref() != Some(&commands) {
        let count = commands.len();
        *current = Some(commands);
        events.publish(crate::adapters::events::SessionEvent::CommandsChanged { count });
    }
}

struct Opening<'a> {
    launch: Launch<'a>,
    settings: Settings,
    process: Option<Process>,
}

impl SessionBackend for Opening<'_> {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            load: false,
        }
    }

    async fn execute(&mut self, cwd: &Path, request: Request<'_>) -> Result<String, Error> {
        let resume = match request {
            Request::New => None,
            Request::Resume(id) => {
                // Pi also accepts file names and ID prefixes. Never interpret a saved ID as either.
                if Uuid::try_parse(id).is_err() || id.len() != 36 {
                    return Err(Error::Configuration);
                }
                Some(id)
            }
            Request::Load(_) => return Err(Error::MethodNotFound),
        };
        let (process, id) = if self.launch.runtime.protocol == Protocol::Pi {
            pi::open(self.launch.program, cwd, resume, &mut self.settings).await?
        } else {
            claude::open(self.launch.program, cwd, resume, &mut self.settings).await?
        };
        self.process = Some(process);
        Ok(id)
    }
}

pub(super) struct Chat {
    pub(super) mcp: super::claude_mcp::Binding,
    pub opened: OpenedSession,
    pub commands: Option<Vec<String>>,
    pub thinking: Option<String>,
    pub image: Option<bool>,
    pub(super) tools: super::NativeTools,
    pub(super) checkpoint: Option<String>,
    process: Option<Process>,
    pub pi: bool,
    limits: Limits,
    serial: u64,
    pub events: Events,
    pub cost_usd: Option<f64>,
    pub usage: Option<Usage>,
    pub reason: StopReason,
    pub model: Option<String>,
    pub models: Option<Vec<String>>,
}

impl Chat {
    pub(super) fn live(&self) -> bool {
        self.process.is_some()
    }
    pub async fn open(
        launch: Launch<'_>,
        cwd: &Path,
        mode: OpenMode<'_>,
        tools: super::NativeTools,
        fork_parent: Option<String>,
    ) -> Result<Self, Error> {
        let pi = launch.runtime.protocol == Protocol::Pi;
        if (pi
            && (tools.reviewer.is_some() || tools.checkpoints || !tools.claude_servers.is_empty()))
            || (!pi && tools.pi_agent_dir.is_some())
        {
            return Err(Error::Configuration);
        }
        let limits = launch.limits;
        let mut backend = Opening {
            launch,
            settings: Settings {
                tools,
                fork_parent,
                ..Default::default()
            },
            process: None,
        };
        let deadline = tokio::time::Instant::now() + limits.setup;
        let opened = tokio::time::timeout_at(deadline, open_session(&mut backend, cwd, mode))
            .await
            .map_err(|_| Error::TimedOut)??;
        let mut chat = Self {
            mcp: Default::default(),
            opened,
            checkpoint: None,
            process: backend.process,
            pi,
            limits,
            serial: 0,
            events: Events::default(),
            cost_usd: None,
            usage: None,
            reason: StopReason::EndTurn,
            tools: backend.settings.tools,
            commands: backend.settings.commands,
            thinking: backend.settings.thinking,
            image: backend.settings.image,
            model: backend.settings.model,
            models: backend.settings.models,
        };
        if !chat.tools.claude_servers.is_empty() {
            tokio::time::timeout_at(deadline, chat.attach_mcp())
                .await
                .map_err(|_| Error::TimedOut)??;
        }
        Ok(chat)
    }

    pub async fn disconnect(self) -> Result<(), Error> {
        if let Some(mut process) = self.process {
            process.close().await?;
        }
        Ok(())
    }

    pub(super) fn prompt_frame(
        &self,
        blocks: Vec<ContentBlock>,
        request: &str,
    ) -> Result<Value, Error> {
        if self.image == Some(false) && blocks.iter().any(|b| matches!(b, ContentBlock::Image(_))) {
            return Err(Error::UnsupportedBlock("image"));
        }
        if self.pi {
            InputFrame::PiPrompt(request).encode(blocks)
        } else {
            InputFrame::Claude(&self.opened.id).encode(blocks)
        }
    }

    pub async fn prompt(
        &mut self,
        blocks: Vec<ContentBlock>,
        steering: Option<crate::adapters::codex::SteeringReceiver>,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<(), Error> {
        crate::prompt::validate(&blocks)?;
        self.serial += 1;
        let request = self.serial.to_string();
        let mut frame = self.prompt_frame(blocks, &request)?;
        let checkpoint = self.tools.checkpoints.then(|| Uuid::new_v4().to_string());
        if let Some(key) = &checkpoint {
            frame["uuid"] = json!(key);
        }
        let line = Process::encode(frame)?;
        tokio::pin!(cancel);
        if futures_util::FutureExt::now_or_never(cancel.as_mut()).is_some() {
            return Err(Error::Cancelled);
        }
        if !self.mcp.required.is_empty() {
            tokio::select! {
                biased;
                _ = &mut cancel => return Err(Error::Cancelled),
                result = self.ensure_mcp() => result?,
            }
        }
        // Taking ownership invalidates the connection on cancellation, timeout, protocol
        // failure or an abandoned future. Never replay an uncertain prompt.
        let mut process = self.process.take().ok_or(Error::SessionClosed)?;
        self.cost_usd = None;
        self.usage = None;
        self.checkpoint = None;
        let mut output = Output {
            checkpoint,
            emit,
            events: self.events.clone(),
            cost_usd: None,
            usage: None,
            reason: StopReason::EndTurn,
            remaining: self.limits.text_bytes,
            idle: Idle::new(self.limits.idle),
            compaction: None,
        };
        let mut sent = false;
        let run = async {
            self.events.record(|s| {
                s.delivery = crate::adapters::events::Delivery::Attempted;
                if self.pi {
                    s.request_id = Some(request.clone());
                }
            });
            process.write(line).await?;
            self.events
                .record(|s| s.delivery = crate::adapters::events::Delivery::Written);
            sent = true;
            if self.pi {
                pi::turn(&mut process, &request, &mut output, steering).await
            } else {
                claude::turn(
                    &mut process,
                    &self.opened.id,
                    &mut output,
                    &self.tools,
                    &mut self.commands,
                )
                .await
            }
        };
        let completed = tokio::select! {
            biased;
            _=&mut cancel=>false,
            result=timeout(self.limits.turn,run)=>{result.map_err(|_|Error::TimedOut)??;true},
        };
        if !completed {
            if sent
                && matches!(
                    timeout(
                        self.limits.cancel_grace,
                        interrupt(&mut process, self.pi, &self.opened.id, &request)
                    )
                    .await,
                    Ok(Ok(()))
                )
            {
                return Err(Error::Cancelled);
            }
            return Err(Error::CancelUnconfirmed);
        }
        self.checkpoint = output.checkpoint;
        self.cost_usd = output.cost_usd;
        self.usage = output.usage;
        self.reason = output.reason;
        self.process = Some(process);
        Ok(())
    }
}

pub(super) struct Output<F> {
    pub(super) checkpoint: Option<String>,
    emit: F,
    pub events: Events,
    pub cost_usd: Option<f64>,
    pub usage: Option<Usage>,
    pub reason: StopReason,
    remaining: usize,
    idle: Idle,
    compaction: Option<String>,
}
impl<F: FnMut(&str)> Output<F> {
    pub(super) fn progress(&mut self) {
        self.idle.reset();
    }

    pub(super) fn notice(&self, notice: crate::adapters::events::Notice) {
        self.events
            .publish(crate::adapters::events::SessionEvent::Notice(notice));
    }

    pub(super) fn compacting(&mut self, status: CompactionStatus) {
        let id = self
            .compaction
            .get_or_insert_with(|| Uuid::new_v4().to_string());
        self.events.compaction(id, status.clone(), None);
        if status != CompactionStatus::InProgress {
            self.compaction = None;
        }
    }
    pub(super) fn text(&mut self, text: &str) -> Result<(), Error> {
        self.remaining = self
            .remaining
            .checked_sub(text.len())
            .ok_or(Error::OutputLimit)?;
        if !text.is_empty() {
            self.events.record(|s| s.running = true);
            (self.emit)(text);
            self.events.text(text);
        }
        Ok(())
    }
    pub(super) async fn next(&mut self, process: &mut Process) -> Result<Value, Error> {
        tokio::select! {
            _=self.idle.expired()=>Err(Error::IdleTimedOut),
            msg=process.read()=>msg,
        }
    }
}

pub(super) enum InputFrame<'a> {
    Claude(&'a str),
    PiPrompt(&'a str),
    PiSteer(&'a str),
}

impl InputFrame<'_> {
    pub(super) fn encode(self, blocks: Vec<ContentBlock>) -> Result<Value, Error> {
        let pi = !matches!(self, Self::Claude(_));
        let mut content = Vec::new();
        let mut message = String::new();
        for block in blocks {
            match block {
                ContentBlock::Text(t) if t.annotations.is_none() && t.meta.is_none() => {
                    if pi {
                        if !content.is_empty() {
                            return Err(Error::UnsupportedBlock("text after Pi image"));
                        }
                        message.push_str(&t.text);
                    } else {
                        content.push(json!({"type":"text","text":t.text}));
                    }
                }
                ContentBlock::Image(i)
                    if i.annotations.is_none() && i.meta.is_none() && i.uri.is_none() =>
                {
                    content.push(if pi {json!({"type":"image","mimeType":i.mime_type,"data":i.data})}
                    else {json!({"type":"image","source":{"type":"base64","media_type":i.mime_type,"data":i.data}})});
                }
                ContentBlock::Audio(_) => return Err(Error::UnsupportedBlock("audio")),
                ContentBlock::ResourceLink(_) => {
                    return Err(Error::UnsupportedBlock("resource_link"));
                }
                ContentBlock::Resource(_) => return Err(Error::UnsupportedBlock("resource")),
                _ => return Err(Error::UnsupportedBlock("extended")),
            }
        }
        let (id, kind) = match self {
            Self::Claude(id) => {
                return Ok(
                    json!({"type":"user","session_id":id,"parent_tool_use_id":null,
            "message":{"role":"user","content":content}}),
                );
            }
            Self::PiPrompt(id) => (id, "prompt"),
            Self::PiSteer(id) => (id, "steer"),
        };
        if message.trim().is_empty() {
            return Err(Error::UnsupportedBlock("Pi requires text"));
        }
        let mut frame = json!({"id":id,"type":kind,"message":message});
        if !content.is_empty() {
            frame["images"] = Value::Array(content);
        }
        Ok(frame)
    }
}

// Anthropic and Pi report uncached input separately. Preserve an unknown counter
// instead of turning partial, malformed or overflowing data into a zero bill.
pub(super) fn tokens(data: &Value, pi: bool) -> Option<Usage> {
    let [input, output, read, write] = if pi {
        ["input", "output", "cacheRead", "cacheWrite"]
    } else {
        [
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
    };
    let optional = |key: &str| match data.get(key) {
        None | Some(Value::Null) => Some(None),
        Some(n) => Some(Some(n.as_u64()?)),
    };
    let read = optional(read)?;
    let write = optional(write)?;
    let input = data[input]
        .as_u64()?
        .checked_add(read.unwrap_or(0))?
        .checked_add(write.unwrap_or(0))?;
    let output = data[output].as_u64()?;
    Some(
        Usage::new(input.checked_add(output)?, input, output)
            .cached_read_tokens(read)
            .cached_write_tokens(write),
    )
}
impl Chat {
    pub(super) async fn control(
        &mut self,
        action: &str,
        mut params: Value,
    ) -> Result<Value, Error> {
        self.serial += 1;
        let id = self.serial.to_string();
        let frame = if self.pi {
            params["type"] = json!(action);
            params["id"] = json!(id);
            params
        } else {
            params["subtype"] = json!(action);
            json!({"type":"control_request","request_id":id,"request":params})
        };
        let line = Process::encode(frame)?;
        let mut process = self.process.take().ok_or(Error::SessionClosed)?;
        let deadline = if action == "compact" {
            self.limits.turn
        } else {
            self.limits.setup
        };
        let result = timeout(deadline, async {
            process.write(line).await?;
            loop {
                let msg = process.read().await?;
                if self.pi {
                    if matches!(
                        msg["type"].as_str(),
                        Some(
                            "auto_compaction_start"
                                | "auto_compaction_end"
                                | "compaction_start"
                                | "compaction_end"
                        )
                    ) {
                        continue;
                    }
                    return pi::pi_response(&msg, &id, action).cloned();
                }
                claude::check_session(&msg, &self.opened.id)?;
                if claude::notification(&msg, &self.opened.id, &mut self.commands, &self.events) {
                    continue;
                }
                match msg["type"].as_str() {
                    // Claude can finish a command after its result and before the next control reply.
                    Some("system" | "rate_limit_event" | "command_lifecycle") => continue,
                    Some("control_request") => claude::decline(&mut process, &msg).await?,
                    Some("control_response") if msg["response"]["request_id"] == id => {
                        return match msg["response"]["subtype"].as_str() {
                            Some("success") => Ok(msg["response"]["response"].clone()),
                            Some("error") => Err(Error::TurnFailed),
                            _ => Err(Error::InvalidResponse),
                        };
                    }
                    _ => return Err(Error::InvalidResponse),
                }
            }
        })
        .await
        .map_err(|_| Error::TimedOut)??;
        self.process = Some(process);
        Ok(result)
    }
    pub async fn set_thinking(&mut self, value: &str) -> Result<(), Error> {
        if self.pi {
            if !matches!(
                value,
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh"
            ) {
                return Err(Error::Configuration);
            }
            self.control("set_thinking_level", json!({"level":value}))
                .await?;
        } else {
            let max = value.parse::<u32>().map_err(|_| Error::Configuration)?;
            self.control(
                "set_max_thinking_tokens",
                json!({"max_thinking_tokens":max}),
            )
            .await?;
        }
        self.thinking = Some(value.to_owned());
        self.events
            .publish(crate::adapters::events::SessionEvent::ConfigChanged);
        Ok(())
    }
    pub fn can_compact(&self) -> bool {
        self.pi || self.commands.iter().flatten().any(|name| name == "compact")
    }
    pub async fn command_names(&mut self) -> Result<Option<Vec<String>>, Error> {
        if self.pi {
            let data = self.control("get_commands", json!({})).await?;
            let commands: Vec<_> = data["commands"]
                .as_array()
                .ok_or(Error::InvalidResponse)?
                .iter()
                .map(|v| {
                    v["name"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or(Error::InvalidResponse)
                })
                .collect::<Result<_, _>>()?;
            replace_commands(&mut self.commands, commands, &self.events);
        }
        Ok(self.commands.clone())
    }
    pub async fn model_ids(&mut self) -> Result<Vec<String>, Error> {
        if self.pi && self.models.as_ref().is_none_or(Vec::is_empty) {
            return self.refresh_model_ids().await;
        }
        self.models.clone().ok_or(Error::MethodNotFound)
    }
    pub async fn refresh_model_ids(&mut self) -> Result<Vec<String>, Error> {
        if !self.pi {
            return Err(Error::MethodNotFound);
        }
        let result = self
            .control("get_available_models", json!({}))
            .await
            .and_then(|data| {
                data["models"]
                    .as_array()
                    .ok_or(Error::InvalidResponse)?
                    .iter()
                    .map(|m| pi::model_id(m).ok_or(Error::InvalidResponse))
                    .collect::<Result<Vec<_>, _>>()
            });
        if self.models.as_ref() != result.as_ref().ok() {
            self.models = result.as_ref().ok().cloned();
            self.events
                .publish(crate::adapters::events::SessionEvent::ModelsChanged);
        }
        result
    }
    pub async fn select(&mut self, id: &str) -> Result<(), Error> {
        if self.model_ids().await?.iter().filter(|m| *m == id).count() != 1 {
            return Err(Error::Configuration);
        }
        if self.pi {
            let (provider, model) = id.split_once('/').ok_or(Error::Configuration)?;
            let data = self
                .control("set_model", json!({"provider":provider,"modelId":model}))
                .await?;
            self.image = pi::image_support(&data);
            if pi::model_id(&data).as_deref() != Some(id) {
                self.process = None;
                return Err(Error::InvalidResponse);
            }
        } else {
            self.control("set_model", json!({"model":id})).await?;
        }
        self.thinking = None;
        self.model = Some(id.into());
        self.events
            .publish(crate::adapters::events::SessionEvent::ConfigChanged);
        Ok(())
    }
    pub async fn compact(&mut self, instructions: Option<&str>) -> Result<(), Error> {
        if !self.can_compact() {
            return Err(Error::MethodNotFound);
        }
        if self.process.is_none() {
            return Err(Error::SessionClosed);
        }
        if let Some(text) = instructions {
            if text.trim().is_empty() {
                return Err(Error::Configuration);
            }
            if text.len() > crate::prompt::MAX_INPUT_BYTES {
                return Err(Error::InputLimit);
            }
        }
        if !self.pi {
            let command = match instructions {
                Some(text) => format!("/compact {text}"),
                None => "/compact".to_owned(),
            };
            self.prompt(vec![command.into()], None, std::future::pending(), |_| {})
                .await?;
            return if self.reason == StopReason::EndTurn {
                Ok(())
            } else {
                Err(Error::TurnFailed)
            };
        }
        let params = match instructions {
            Some(text) => json!({"customInstructions":text}),
            None => json!({}),
        };
        let id = Uuid::new_v4().to_string();
        self.events
            .compaction(&id, CompactionStatus::InProgress, None);
        let result = self.control("compact", params).await;
        match result {
            Ok(data) => {
                let summary = data["summary"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= self.limits.text_bytes);
                self.events
                    .compaction(&id, CompactionStatus::Completed, summary);
                Ok(())
            }
            Err(e) => {
                self.events.compaction(&id, CompactionStatus::Failed, None);
                Err(e)
            }
        }
    }
}

// An abort acknowledgement alone does not prove the model stopped. Always discard the
// cancelled process, since a tool reply or steering request may still be in flight.
async fn interrupt(
    process: &mut Process,
    pi: bool,
    session: &str,
    turn: &str,
) -> Result<(), Error> {
    let id = format!("cancel-{turn}");
    process
        .send(if pi {
            json!({"type":"abort","id":id})
        } else {
            json!({"type":"control_request","request_id":id,"request":{"subtype":"interrupt"}})
        })
        .await?;
    let (mut ack, mut stopped) = (false, false);
    while !ack || !stopped {
        let msg = process.read().await?;
        if pi {
            if msg["type"] == "response" && msg["id"] == id {
                pi::pi_response(&msg, &id, "abort")?;
                ack = true;
            } else if msg["type"] == "agent_settled" {
                if msg["aborted"] != true {
                    return Err(Error::CancelUnconfirmed);
                }
                stopped = true;
            }
        } else {
            claude::check_session(&msg, session)?;
            match msg["type"].as_str() {
                Some("control_request") => claude::decline(process, &msg).await?,
                Some("control_response") if msg["response"]["request_id"] == id => {
                    if msg["response"]["subtype"] != "success" {
                        return Err(Error::CancelUnconfirmed);
                    }
                    ack = true;
                }
                Some("result")
                    if msg["session_id"] == session && msg["parent_tool_use_id"].is_null() =>
                {
                    // Claude Code 2.1.346 reports an aborted stream as a failed
                    // result. Only accept explicit aborts alongside the interrupt ACK.
                    let aborted = msg["subtype"] == "error_during_execution"
                        && msg["is_error"] == true
                        && matches!(
                            msg["terminal_reason"].as_str(),
                            Some("aborted_streaming" | "aborted_tools")
                        );
                    if !aborted && msg["subtype"] != "interrupted" && msg["interrupted"] != true {
                        return Err(Error::CancelUnconfirmed);
                    }
                    stopped = true;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
