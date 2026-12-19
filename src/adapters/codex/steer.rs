use super::{Wire, wire};
use crate::Error;
use serde_json::{Value, json};
use std::future::pending;
use tokio::sync::{mpsc, oneshot};

type Reply = oneshot::Sender<Result<(), Error>>;
pub(super) struct Instruction(String, Reply);

/// A single turn's text input handle. Dropped receivers never forward data to later turns.
#[derive(Clone)]
pub struct Steering(mpsc::Sender<Instruction>);
/// Move this into exactly one prompt_steerable call.
pub struct SteeringReceiver(mpsc::Receiver<Instruction>);

/// Create a bounded turn-specific channel. Drive the prompt and handle concurrently.
pub fn steering() -> (Steering, SteeringReceiver) {
    let (tx, rx) = mpsc::channel(4);
    (Steering(tx), SteeringReceiver(rx))
}

impl Steering {
    /// Append text to the running turn. Returns only after server acceptance or failure.
    /// Dropping this future cannot withdraw an instruction already sent.
    pub async fn steer(&self, text: &str) -> Result<(), Error> {
        if text.trim().is_empty() {
            return Err(Error::EmptyPrompt);
        }
        if text.len() > wire::MAX_FRAME {
            return Err(Error::InputLimit);
        }
        let (tx, rx) = oneshot::channel();
        self.0
            .send(Instruction(text.into(), tx))
            .await
            .map_err(|_| Error::SessionClosed)?;
        rx.await.map_err(|_| Error::SessionClosed)?
    }
}

/// At most one outstanding RPC. Keep polling normal events while awaiting its reply.
pub(super) struct Inbox {
    receiver: Option<SteeringReceiver>,
    outstanding: Option<(u64, Reply)>,
}
impl Inbox {
    pub fn new(receiver: Option<SteeringReceiver>) -> Self {
        Self {
            receiver,
            outstanding: None,
        }
    }
    pub fn waiting(&self) -> bool {
        self.outstanding.is_some()
    }
    pub async fn next(&mut self) -> Instruction {
        if self.outstanding.is_none()
            && let Some(rx) = &mut self.receiver
            && let Some(instruction) = rx.0.recv().await
        {
            return instruction;
        }
        pending().await
    }
    pub async fn send(
        &mut self,
        wire: &mut Wire,
        thread: &str,
        turn: &str,
        instruction: Instruction,
    ) -> Result<(), Error> {
        let Instruction(text, reply) = instruction;
        if reply.is_closed() {
            return Ok(());
        }
        let params =
            json!({"threadId":thread,"expectedTurnId":turn,"input":[{"type":"text","text":text}]});
        match wire.request("turn/steer", params).await {
            Ok(id) => self.outstanding = Some((id, reply)),
            Err(Error::InputLimit) => {
                let _ = reply.send(Err(Error::InputLimit));
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }
    pub fn reply(&mut self, msg: Value, turn: &str) -> Result<(), Error> {
        let (id, sender) = self.outstanding.take().ok_or(Error::InvalidResponse)?;
        let result = wire::result(msg, id).and_then(|v| {
            if v["turnId"] == turn {
                Ok(())
            } else {
                Err(Error::InvalidResponse)
            }
        });
        let invalid = result == Err(Error::InvalidResponse);
        let _ = sender.send(result);
        if invalid {
            return Err(Error::InvalidResponse);
        }
        Ok(())
    }
    pub async fn drain(&mut self, wire: &mut Wire, turn: &str) -> Result<(), Error> {
        self.receiver = None;
        while self.waiting() {
            let msg = wire.read().await?;
            if msg.get("method").is_none() {
                self.reply(msg, turn)?;
            } else if msg.get("id").is_some() {
                wire.send(wire::declined(&msg)).await?;
            }
        }
        Ok(())
    }
}
#[cfg(feature = "runtimes")]
impl SteeringReceiver {
    pub(crate) async fn instruction(&mut self) -> (String, Reply) {
        loop {
            match self.0.recv().await {
                Some(Instruction(text, reply)) if !reply.is_closed() => return (text, reply),
                Some(_) => continue,
                None => return pending().await,
            }
        }
    }
}
