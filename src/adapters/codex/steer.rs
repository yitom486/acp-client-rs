use super::{InputModalities, Wire, input::Input, wire};
use crate::{Error, prompt::ContentBlock};
use serde_json::{Value, json};
use std::future::pending;
use tokio::sync::{mpsc, oneshot};

type Reply = oneshot::Sender<Result<(), Error>>;
pub(super) struct Instruction(Vec<ContentBlock>, Reply);

/// A single turn's input handle. Dropped receivers never forward data to later turns.
#[derive(Clone)]
pub struct Steering(mpsc::Sender<Instruction>);
/// Move this into exactly one prompt_steerable call.
pub struct SteeringReceiver(
    mpsc::Receiver<Instruction>,
    #[cfg(feature = "runtimes")] Steering,
);

/// Create a bounded turn-specific channel. Drive the prompt and handle concurrently.
pub fn steering() -> (Steering, SteeringReceiver) {
    let (tx, rx) = mpsc::channel(4);
    let sender = Steering(tx);
    let receiver = SteeringReceiver(
        rx,
        #[cfg(feature = "runtimes")]
        sender.clone(),
    );
    (sender, receiver)
}

impl Steering {
    /// Append text to the running turn. Returns only after server acceptance or failure.
    /// Dropping this future cannot withdraw an instruction already sent.
    pub async fn steer(&self, text: &str) -> Result<(), Error> {
        if text.len() > wire::MAX_FRAME {
            return Err(Error::InputLimit);
        }
        self.steer_blocks(vec![text.to_owned().into()]).await
    }

    /// Append ordered ACP content to this turn. For Codex, call input_modalities
    /// before starting the turn to confirm image or audio support. Pi accepts
    /// nonempty text followed by images. Invalid input leaves the turn running.
    pub async fn steer_blocks(&self, blocks: Vec<ContentBlock>) -> Result<(), Error> {
        crate::prompt::validate(&blocks)?;
        let (tx, rx) = oneshot::channel();
        self.0
            .send(Instruction(blocks, tx))
            .await
            .map_err(|_| Error::SessionClosed)?;
        rx.await.map_err(|_| Error::SessionClosed)?
    }
}

/// At most one outstanding RPC. Keep polling normal events while awaiting its reply.
pub(super) struct Inbox {
    receiver: Option<SteeringReceiver>,
    caps: InputModalities,
    outstanding: Option<(u64, Reply)>,
}
impl Inbox {
    pub fn new(receiver: Option<SteeringReceiver>, caps: InputModalities) -> Self {
        Self {
            receiver,
            caps,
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
        let Instruction(blocks, reply) = instruction;
        if reply.is_closed() {
            return Ok(());
        }
        let input = match Input::encode(blocks).and_then(|input| input.checked(self.caps)) {
            Ok(input) => input,
            Err(err) => {
                let _ = reply.send(Err(err));
                return Ok(());
            }
        };
        let mut params = json!({"threadId":thread,"expectedTurnId":turn});
        params["input"] = input;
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
    // Only the receiver can issue another sender to its own single-use channel.
    pub(crate) fn sender(&self) -> Steering {
        self.1.clone()
    }

    pub(crate) async fn instruction(&mut self) -> (Vec<ContentBlock>, Reply) {
        loop {
            match self.0.recv().await {
                Some(Instruction(blocks, reply)) if !reply.is_closed() => return (blocks, reply),
                Some(_) => continue,
                None => return pending().await,
            }
        }
    }
}
