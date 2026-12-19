use crate::Error;
use futures_util::StreamExt;
use process_wrap::tokio::*;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::AsyncWriteExt,
    process::{ChildStdin, ChildStdout},
    time::timeout,
};
use tokio_util::codec::{FramedRead, LinesCodec};

pub(super) const MAX_FRAME: usize = 8 * 1024 * 1024;

/// Single-flight App Server transport. No background reader or detached tasks.
pub(super) struct Wire {
    child: Option<Box<dyn ChildWrapper>>,
    input: Option<ChildStdin>,
    output: FramedRead<ChildStdout, LinesCodec>,
    serial: u64,
}

impl Wire {
    pub fn spawn(program: &Path, cwd: &Path) -> Result<Self, Error> {
        let mut cmd = CommandWrap::with_new(program, |cmd| {
            cmd.args(["app-server", "--listen", "stdio://"])
                .current_dir(cwd)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
        });
        cmd.wrap(KillOnDrop);
        #[cfg(unix)]
        cmd.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        cmd.wrap(JobObject);
        let mut child = cmd.spawn().map_err(|_| Error::Disconnected)?;
        let input = child.stdin().take().ok_or(Error::Disconnected)?;
        let stdout = child.stdout().take().ok_or(Error::Disconnected)?;
        Ok(Self {
            child: Some(child),
            input: Some(input),
            output: FramedRead::new(stdout, LinesCodec::new_with_max_length(MAX_FRAME)),
            serial: 0,
        })
    }

    pub async fn send(&mut self, value: Value) -> Result<(), Error> {
        let mut line = serde_json::to_vec(&value).map_err(|_| Error::Configuration)?;
        if line.len() > MAX_FRAME {
            return Err(Error::Configuration);
        }
        line.push(b'\n');
        self.input
            .as_mut()
            .ok_or(Error::SessionClosed)?
            .write_all(&line)
            .await
            .map_err(|_| Error::Disconnected)
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Result<u64, Error> {
        self.serial += 1;
        self.send(json!({"method":method,"id":self.serial,"params":params}))
            .await?;
        Ok(self.serial)
    }

    // FramedRead retains partial lines when a deadline wins a select.
    pub async fn read(&mut self) -> Result<Value, Error> {
        let frame = self
            .output
            .next()
            .await
            .ok_or(Error::Disconnected)?
            .map_err(|_| Error::InvalidResponse)?;
        let msg: Value = serde_json::from_str(&frame).map_err(|_| Error::InvalidResponse)?;
        match msg.get("method") {
            Some(Value::String(method))
                if !method.is_empty()
                    && msg.get("id").is_none_or(|id| id.is_string() || id.is_i64())
                    && msg.get("result").is_none()
                    && msg.get("error").is_none() => {}
            None if msg["id"].is_u64() => {}
            _ => return Err(Error::InvalidResponse),
        }
        Ok(msg)
    }

    pub async fn rpc(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let id = self.request(method, params).await?;
        loop {
            let msg = self.read().await?;
            if msg["method"].is_string() {
                if msg.get("id").is_some() {
                    self.reply(&msg, false).await?;
                }
                continue;
            }
            return result(msg, id);
        }
    }

    // The reviewer can only approve an individual command or file change.
    pub async fn reply(&mut self, msg: &Value, allow: bool) -> Result<(), Error> {
        let id = &msg["id"];
        let result =
            match msg["method"].as_str().unwrap_or_default() {
                "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                    json!({"decision":if allow {"accept"} else {"decline"}})
                }
                "item/permissions/requestApproval" => json!({"permissions":{},"scope":"turn"}),
                "item/tool/requestUserInput" => json!({"answers":{}}),
                "mcpServer/elicitation/request" => json!({"action":"cancel"}),
                _ => return self
                    .send(json!({"id":id,"error":{"code":-32601,"message":"unsupported request"}}))
                    .await,
            };
        self.send(json!({"id":id,"result":result})).await
    }

    pub async fn close(&mut self) -> Result<(), Error> {
        self.input.take();
        let child = self.child.as_mut().ok_or(Error::SessionClosed)?;
        let exit = timeout(Duration::from_secs(2), child.wait()).await;
        let status = match exit {
            Ok(status) => status.map_err(|_| Error::Disconnected)?,
            Err(_) => {
                let _ = child.start_kill();
                timeout(Duration::from_secs(2), child.wait())
                    .await
                    .map_err(|_| Error::TimedOut)?
                    .map_err(|_| Error::Disconnected)?;
                self.child.take();
                return Err(Error::TimedOut);
            }
        };
        self.child.take();
        if status.success() {
            Ok(())
        } else {
            Err(Error::Disconnected)
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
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
