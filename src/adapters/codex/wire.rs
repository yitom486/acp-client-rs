pub(super) use crate::adapters::jsonl::MAX_FRAME;
use crate::adapters::jsonl::Process;
use crate::{
    Error,
    adapters::events::{Events, SessionEvent},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{mpsc, oneshot};

pub(super) struct Outbound {
    pub line: Vec<u8>,
    pub request: Option<(u64, mpsc::WeakSender<Value>)>,
    pub reply: Option<(Value, mpsc::WeakSender<Value>)>,
    pub written: oneshot::Sender<()>,
}

enum Endpoint {
    Direct(Process),
    Shared {
        writes: mpsc::Sender<Outbound>,
        destination: mpsc::Sender<Value>,
        inbox: mpsc::Receiver<Value>,
    },
}

pub(super) struct Wire {
    endpoint: Endpoint,
    pub(super) serial: Arc<AtomicU64>,
    pub(super) events: Events,
}

pub(super) struct Request {
    pub(super) id: u64,
    line: Vec<u8>,
}

impl Wire {
    pub fn spawn(config: &super::Config, cwd: &Path) -> Result<Self, Error> {
        let env: Vec<_> = config
            .environment
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        Ok(Self {
            endpoint: Endpoint::Direct(Process::spawn_with_env(
                &config.program,
                cwd,
                &["app-server", "--listen", "stdio://"],
                &env,
            )?),
            serial: Default::default(),
            events: Default::default(),
        })
    }
    pub fn shared(writes: mpsc::Sender<Outbound>, serial: Arc<AtomicU64>) -> Self {
        let (destination, inbox) = mpsc::channel(32);
        Self {
            endpoint: Endpoint::Shared {
                writes,
                destination,
                inbox,
            },
            serial,
            events: Default::default(),
        }
    }
    pub fn destination(&self) -> Option<mpsc::WeakSender<Value>> {
        match &self.endpoint {
            Endpoint::Shared { destination, .. } => Some(destination.downgrade()),
            Endpoint::Direct(_) => None,
        }
    }
    pub(super) async fn write(
        &mut self,
        line: Vec<u8>,
        id: Option<u64>,
        reply: Option<Value>,
    ) -> Result<(), Error> {
        match &mut self.endpoint {
            Endpoint::Direct(process) => process.write(line).await,
            Endpoint::Shared {
                writes,
                destination,
                ..
            } => {
                let (written, ready) = oneshot::channel();
                writes
                    .send(Outbound {
                        line,
                        request: id.map(|id| (id, destination.downgrade())),
                        reply: reply.map(|id| (id, destination.downgrade())),
                        written,
                    })
                    .await
                    .map_err(|_| Error::Disconnected)?;
                ready.await.map_err(|_| Error::Disconnected)
            }
        }
    }
    pub async fn send(&mut self, value: Value) -> Result<(), Error> {
        let reply = value.get("id").cloned();
        self.write(Process::encode(value)?, None, reply).await
    }
    pub async fn request(&mut self, method: &str, params: Value) -> Result<u64, Error> {
        let request = self.prepare(method, params)?;
        self.send_request(request).await
    }

    pub fn prepare(&mut self, method: &str, params: Value) -> Result<Request, Error> {
        let id = self.serial.fetch_add(1, Ordering::Relaxed) + 1;
        let mut msg = json!({"method":method,"id":id});
        msg["params"] = params;
        Ok(Request {
            id,
            line: Process::encode(msg)?,
        })
    }

    pub async fn send_request(&mut self, request: Request) -> Result<u64, Error> {
        self.write(request.line, Some(request.id), None).await?;
        Ok(request.id)
    }

    pub async fn read(&mut self) -> Result<Value, Error> {
        let msg = match &mut self.endpoint {
            Endpoint::Direct(process) => process.read().await?,
            Endpoint::Shared { inbox, .. } => return inbox.recv().await.ok_or(Error::Disconnected),
        };
        match msg.get("method") {
            Some(Value::String(method))
                if !method.is_empty()
                    && msg.get("id").is_none_or(|id| id.is_string() || id.is_i64())
                    && msg.get("result").is_none()
                    && msg.get("error").is_none() => {}
            None if msg["id"].is_u64() => {}
            _ => return Err(Error::InvalidResponse),
        }
        // Account notifications can precede any response, including turn/start.
        if msg.get("id").is_none() {
            match msg["method"].as_str() {
                Some("skills/changed") => self.events.publish(SessionEvent::SkillsChanged),
                Some("account/updated") => self.events.publish(SessionEvent::AccountChanged),
                Some("account/rateLimits/updated") => {
                    self.events.publish(SessionEvent::RateLimitsChanged)
                }
                _ => {}
            }
        }
        Ok(msg)
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        self.rpc_with(method, params, result).await
    }

    pub(super) async fn rpc_with(
        &mut self,
        method: &str,
        params: Value,
        decode: fn(Value, u64) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let id = self.request(method, params).await?;
        loop {
            let msg = self.read().await?;
            if msg["method"].is_string() {
                if msg.get("id").is_some() {
                    self.send(declined(&msg)).await?;
                }
                continue;
            }
            return decode(msg, id);
        }
    }

    pub fn is_alive(&mut self) -> bool {
        match &mut self.endpoint {
            Endpoint::Direct(process) => process.is_alive(),
            Endpoint::Shared { writes, .. } => !writes.is_closed(),
        }
    }

    pub async fn close(&mut self) -> Result<(), Error> {
        match &mut self.endpoint {
            Endpoint::Direct(process) => process.close().await,
            Endpoint::Shared { .. } => Ok(()),
        }
    }
}
pub(super) fn result(mut msg: Value, id: u64) -> Result<Value, Error> {
    if msg["id"] != id || msg.get("result").is_some() == msg.get("error").is_some() {
        return Err(Error::InvalidResponse);
    }
    if let Some(e) = msg.get("error") {
        let code = e["code"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .ok_or(Error::InvalidResponse)?;
        return Err(match code {
            -32601 => Error::MethodNotFound,
            -32800 => Error::Cancelled,
            _ => Error::Rpc(code),
        });
    }
    Ok(msg["result"].take())
}

pub(super) fn declined(msg: &Value) -> Value {
    let id = &msg["id"];
    let result = match msg["method"].as_str().unwrap_or_default() {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            json!({"decision":"decline"})
        }
        "item/permissions/requestApproval" => json!({"permissions":{},"scope":"turn"}),
        "item/tool/requestUserInput" => json!({"answers":{}}),
        "mcpServer/elicitation/request" => json!({"action":"cancel"}),
        _ => return json!({"id":id,"error":{"code":-32601,"message":"unsupported request"}}),
    };
    json!({"id":id,"result":result})
}
