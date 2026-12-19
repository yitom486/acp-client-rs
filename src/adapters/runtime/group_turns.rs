use super::*;
use futures_util::future::join_all;

/// Cancels an active turn in this group by SDK session ID. Keep awaiting the
/// prompt to learn whether cancellation was confirmed. No cancellation is queued.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<Mutex<HashMap<SessionId, oneshot::Sender<()>>>>);
impl Cancellation {
    /// True if the signal reached a live turn. False for idle or unknown IDs.
    pub fn cancel(&self, note: CancelNotification) -> Result<bool, Error> {
        if note.meta.is_some() {
            return Err(Error::Configuration);
        }
        Ok(self
            .0
            .lock()
            .unwrap()
            .remove(&note.session_id)
            .is_some_and(|tx| tx.send(()).is_ok()))
    }
}

struct Signal {
    id: SessionId,
    receiver: oneshot::Receiver<()>,
    handle: Cancellation,
}
impl Drop for Signal {
    fn drop(&mut self) {
        self.handle.0.lock().unwrap().remove(&self.id);
    }
}

enum Active<'a> {
    Acp(&'a mut stdio::Conversation),
    Codex(&'a mut codex::Conversation),
    Native(&'a mut native::Chat),
}
impl Active<'_> {
    async fn prompt(
        self,
        req: PromptRequest,
        mut signal: Signal,
        sink: Sink,
    ) -> Result<PromptResponse, Error> {
        let mut active = self;
        let events = match &mut active {
            Active::Acp(chat) => chat.events_mut(),
            Active::Codex(chat) => &mut chat.events,
            Active::Native(chat) => &mut chat.events,
        };
        sink.install(&req.session_id, events);
        let cancelled = async {
            let _ = (&mut signal.receiver).await;
        };
        let result = match active {
            Active::Acp(chat) => chat
                .prompt_blocks_until(req.prompt, cancelled, |_| {})
                .await
                .map(|reason| chat.prompt_response(reason)),
            Active::Codex(chat) => chat
                .prompt_blocks_until(req.prompt, cancelled, |_| {})
                .await
                .map(|_| codex_response(chat, StopReason::EndTurn)),
            Active::Native(chat) => chat
                .prompt(req.prompt, None, cancelled, |_| {})
                .await
                .map(|_| PromptResponse::new(chat.reason).usage(chat.usage.clone())),
        };
        match result {
            Err(Error::Cancelled) => Ok(PromptResponse::new(StopReason::Cancelled)),
            other => other,
        }
    }
}

async fn batch<const N: usize>(
    active: [Active<'_>; N],
    requests: [PromptRequest; N],
    handle: Cancellation,
    sink: Sink,
) -> Result<[Result<PromptResponse, Error>; N], Error> {
    let turns = active.into_iter().zip(requests).map(|(chat, req)| {
        let (tx, receiver) = oneshot::channel();
        let id = req.session_id.clone();
        handle.0.lock().unwrap().insert(id.clone(), tx);
        let signal = Signal {
            id,
            receiver,
            handle: handle.clone(),
        };
        chat.prompt(req, signal, sink.clone())
    });
    join_all(turns)
        .await
        .try_into()
        .map_err(|_| Error::InvalidResponse)
}

impl SessionGroup<'_> {
    /// All subsequent updates use SDK session/update notifications with the actual
    /// session ID. Keep this synchronous callback nonblocking.
    pub fn on_update(&mut self, send: impl Fn(SessionNotification) + Send + Sync + 'static) {
        self.sink.update = Some(Arc::new(send));
    }

    /// Replace the synchronous observer for future turns, including batches.
    /// Active turns keep their original observer. Tool data may contain secrets.
    /// Only start_turn delivers NativePayload::Finished. Keep callbacks nonblocking.
    pub fn on_native_event(
        &mut self,
        send: impl Fn(crate::adapters::runtime::NativeEvent<'_>) + Send + Sync + 'static,
    ) {
        self.sink.native = Some((self.launch.runtime.protocol, Arc::new(send)));
    }

    /// Clone before borrowing the group for a prompt or batch.
    pub fn cancellation(&self) -> Cancellation {
        self.cancel.clone()
    }

    /// Send one session/prompt and return the SDK stop reason and optional usage.
    pub async fn prompt(&mut self, req: PromptRequest) -> Result<PromptResponse, Error> {
        let [reply] = Box::pin(self.prompt_many([req])).await?;
        reply
    }

    /// Concurrent independent session/prompt calls, returned in input order.
    /// Outer failures concern routing or the transport. A turn failure does not
    /// cancel its siblings. Duplicate targets fail before any prompt is sent.
    pub async fn prompt_many<const N: usize>(
        &mut self,
        requests: [PromptRequest; N],
    ) -> Result<[Result<PromptResponse, Error>; N], Error> {
        self.collect_turns();
        if N == 0 {
            return Err(Error::Configuration);
        }
        let mut seen = HashSet::new();
        for request in &requests {
            if request.meta.is_some() {
                return Err(Error::Configuration);
            }
            if self.busy.contains_key(&request.session_id) || !seen.insert(&request.session_id) {
                return Err(Error::SessionAlreadyOpen);
            }
            crate::prompt::validate(&request.prompt)?;
        }
        let keys = requests.each_ref().map(|r| r.session_id.clone());
        let ids = keys.each_ref().map(|id| id.0.as_ref());
        let cancel = self.cancel.clone();
        let sink = self.sink.clone();
        match &mut self.sessions {
            Sessions::Acp(Some(g)) => {
                g.run_many(ids, async move |chats| {
                    batch(chats.map(Active::Acp), requests, cancel, sink).await
                })
                .await
            }
            Sessions::Codex(Some(g)) => {
                g.run_many(ids, async move |chats| {
                    batch(chats.map(Active::Codex), requests, cancel, sink).await
                })
                .await
            }
            Sessions::Native(v) => {
                let mut indices = [0; N];
                for (i, key) in ids.into_iter().enumerate() {
                    indices[i] = index(v, key)?;
                }
                let chats = v
                    .get_disjoint_mut(indices)
                    .map_err(|_| Error::SessionAlreadyOpen)?;
                batch(chats.map(Active::Native), requests, cancel, sink).await
            }
            _ => Err(Error::ResourceNotFound),
        }
    }
}
