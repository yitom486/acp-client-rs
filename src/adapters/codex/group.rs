//! A single App Server driver, with independent logical wires for loaded threads.
use super::{
    Config, Conversation, Wire, attach,
    wire::{self, Outbound},
};
use crate::{
    Error, OpenMode, OpenedSession,
    adapters::events::{Events, SessionEvent},
};
use futures_util::{FutureExt, future::Shared};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    pin::Pin,
    sync::{Arc, Mutex, atomic::AtomicU64},
};
use tokio::sync::{mpsc, oneshot};

#[cfg(feature = "runtimes")]
type Checkout = (
    Conversation,
    futures_util::future::BoxFuture<'static, Error>,
    Box<dyn FnOnce() + Send>,
);
type Destination = mpsc::WeakSender<Value>;
type Driver = Pin<Box<dyn Future<Output = Result<(), Error>> + Send>>;

#[derive(Default)]
struct Routes {
    active: HashMap<String, Destination>,
    dynamic: HashMap<String, Destination>,
    listeners: HashMap<String, Events>,
}

struct Server {
    routes: Arc<Mutex<Routes>>,
    writes: mpsc::Sender<Outbound>,
    serial: Arc<AtomicU64>,
    stop: oneshot::Sender<()>,
    driver: Option<Shared<Driver>>,
}

impl Server {
    fn new(mut wire: Wire) -> Self {
        // The router now publishes account notifications to every listener,
        // including the original conversation, exactly once.
        wire.events = Events::default();
        let routes = Arc::new(Mutex::new(Routes::default()));
        let router = routes.clone();
        let serial = wire.serial.clone();
        let (writes, rx) = mpsc::channel(16);
        let (stop, stopped) = oneshot::channel();
        let driver: Driver = Box::pin(async move {
            tokio::select! {
                biased;
                _ = stopped => wire.close().await,
                result = pump(&mut wire, rx, router) => result,
            }
        });
        Self {
            routes,
            writes,
            serial,
            stop,
            driver: Some(driver.shared()),
        }
    }

    fn endpoint(&self) -> Wire {
        Wire::shared(self.writes.clone(), self.serial.clone())
    }

    async fn drive<T>(
        &mut self,
        operation: impl Future<Output = Result<T, Error>>,
    ) -> Result<T, Error> {
        let driver = self.driver.as_mut().ok_or(Error::SessionClosed)?;
        tokio::select! {
            biased;
            result = operation => result,
            result = driver => {
                self.driver = None;
                Err(result.err().unwrap_or(Error::Disconnected))
            }
        }
    }
}

// Server requests are connection-scoped. A response must come from the same
// inbox that received the request, even when different turns reuse an item ID.
struct Review {
    thread: String,
    turn: Option<String>,
    target: Destination,
}

#[derive(Default)]
struct Pending {
    calls: HashMap<u64, Destination>,
    reviews: HashMap<Value, Review>,
}

impl Pending {
    async fn write(&mut self, wire: &mut Wire, out: Outbound) -> Result<(), Error> {
        if out.written.is_closed() {
            return Ok(());
        }
        if let Some((id, target)) = out.request
            && (self.calls.len() >= 256 || self.calls.insert(id, target).is_some())
        {
            return Err(Error::InvalidResponse);
        }
        if let Some((id, source)) = out.reply {
            let Some(review) = self.reviews.remove(&id) else {
                // An already rescinded approval must never reach the server.
                let _ = out.written.send(());
                return Ok(());
            };
            if !review
                .target
                .upgrade()
                .zip(source.upgrade())
                .is_some_and(|(a, b)| a.same_channel(&b))
            {
                return Err(Error::InvalidResponse);
            }
        }
        wire.write(out.line, None, None).await?;
        let _ = out.written.send(());
        Ok(())
    }

    fn observe(&mut self, msg: &Value, target: Option<&mpsc::Sender<Value>>) -> Result<(), Error> {
        let Some(method) = msg["method"].as_str() else {
            return Ok(());
        };
        let params = &msg["params"];
        if let Some(id) = msg.get("id") {
            if self.reviews.contains_key(id) {
                return Err(Error::InvalidResponse);
            }
            if let Some(tx) = target {
                if self.reviews.len() >= 256 {
                    return Err(Error::OutputLimit);
                }
                self.reviews.insert(
                    id.clone(),
                    Review {
                        thread: params["threadId"]
                            .as_str()
                            .ok_or(Error::InvalidResponse)?
                            .to_owned(),
                        turn: params["turnId"].as_str().map(str::to_owned),
                        target: tx.downgrade(),
                    },
                );
            }
        } else if method == "serverRequest/resolved" {
            let id = &params["requestId"];
            if self
                .reviews
                .get(id)
                .is_some_and(|r| params["threadId"] == r.thread)
            {
                self.reviews.remove(id);
            }
        } else if method == "turn/completed"
            && let Some(turn) = params["turn"]["id"].as_str()
        {
            self.reviews.retain(|_, r| {
                params["threadId"] != r.thread || r.turn.as_deref().is_some_and(|t| t != turn)
            });
        }
        Ok(())
    }
}

// Only this future reads and writes the actual pipe. It stays pinned between
// host calls, including when a deadline wins during a partial write.
async fn pump(
    wire: &mut Wire,
    mut rx: mpsc::Receiver<Outbound>,
    routes: Arc<Mutex<Routes>>,
) -> Result<(), Error> {
    let mut pending = Pending::default();
    loop {
        let msg = tokio::select! {
            out = rx.recv() => {
                pending.write(wire, out.ok_or(Error::Disconnected)?).await?;
                continue;
            }
            incoming = wire.read() => incoming?,
        };
        let target = if let Some(method) = msg["method"].as_str() {
            let registry = routes.lock().unwrap();
            if msg.get("id").is_none() {
                let event = match method {
                    "skills/changed" => Some(SessionEvent::SkillsChanged),
                    "account/updated" => Some(SessionEvent::AccountChanged),
                    "account/rateLimits/updated" => Some(SessionEvent::RateLimitsChanged),
                    _ => None,
                };
                if let Some(event) = event {
                    for listener in registry.listeners.values() {
                        listener.publish(event.clone());
                    }
                    continue;
                }
            }
            msg["params"]["threadId"]
                .as_str()
                .and_then(|id| registry.dynamic.get(id).or_else(|| registry.active.get(id)))
                .and_then(Destination::upgrade)
        } else {
            let id = msg["id"].as_u64().ok_or(Error::InvalidResponse)?;
            pending
                .calls
                .remove(&id)
                .ok_or(Error::InvalidResponse)?
                .upgrade()
        };
        pending.observe(&msg, target.as_ref())?;
        if let Some(tx) = target {
            tx.try_send(msg).map_err(|_| Error::OutputLimit)?;
            // Let the targeted consumer drain its bounded inbox before another burst.
            tokio::task::yield_now().await;
        } else if msg.get("id").is_some() && msg.get("method").is_some() {
            wire.send(wire::declined(&msg)).await?;
        }
    }
}

/// Multiple Codex threads for one trusted workspace and one local account.
/// Use run_many to drive concurrent turns. App Server is polled only during
/// operations. An unexpected process exit invalidates every thread.
#[must_use = "await disconnect to stop the shared App Server"]
pub struct ThreadGroup {
    server: Server,
    chats: Vec<Conversation>,
    cwd: PathBuf,
    program: PathBuf,
    environment: std::collections::BTreeMap<String, String>,
    experimental: bool,
    abandoned: HashSet<String>,
    usable: bool,
}

impl Conversation {
    /// Transfer this live thread and its already initialized server to a group.
    pub fn into_threads(mut self) -> Result<ThreadGroup, Error> {
        let wire = self.wire.take().ok_or(Error::SessionClosed)?;
        let server = Server::new(wire);
        let mut endpoint = server.endpoint();
        endpoint.events = self.events.clone();
        self.wire = Some(endpoint);
        self.shared = true;
        server
            .routes
            .lock()
            .unwrap()
            .listeners
            .insert(self.opened.id.clone(), self.events.clone());
        Ok(ThreadGroup {
            server,
            cwd: self.cwd.clone(),
            program: self.config.program.clone(),
            environment: self.config.environment.clone(),
            experimental: self.config.experimental(),
            chats: vec![self],
            abandoned: HashSet::new(),
            usable: true,
        })
    }
}

impl ThreadGroup {
    fn live(&self) -> bool {
        self.usable
            && self
                .server
                .driver
                .as_ref()
                .is_some_and(|d| d.peek().is_none())
    }

    #[cfg(feature = "runtimes")]
    pub(crate) async fn list_page(
        &mut self,
        archived: bool,
        cursor: Option<&str>,
        limits: super::Limits,
    ) -> Result<crate::adapters::sessions::SessionPage, Error> {
        if !self.live() {
            return Err(Error::SessionClosed);
        }
        let mut wire = self.server.endpoint();
        self.server.routes.lock().unwrap().active.clear();
        self.server
            .drive(async {
                tokio::time::timeout(
                    limits.setup,
                    super::lifecycle::list_on(&mut wire, &self.cwd, archived, cursor),
                )
                .await
                .map_err(|_| Error::TimedOut)?
            })
            .await
    }
    /// Local identities, including threads pending release.
    pub fn threads(&self) -> impl Iterator<Item = &OpenedSession> {
        self.chats.iter().map(Conversation::opened)
    }
    fn index(&self, id: &str) -> Option<usize> {
        self.chats.iter().position(|c| c.opened.id == id)
    }

    /// Inspect one loaded thread, for example to subscribe to child events.
    pub fn conversation(&self, id: &str) -> Result<&Conversation, Error> {
        if !self.live() {
            return Err(Error::SessionClosed);
        }
        let chat = &self.chats[self.index(id).ok_or(Error::ResourceNotFound)?];
        chat.wire.as_ref().ok_or(Error::SessionClosed)?;
        Ok(chat)
    }

    #[cfg(feature = "runtimes")]
    pub(crate) fn checkout(&mut self, id: &str) -> Result<Checkout, Error> {
        let destination = self
            .conversation(id)?
            .wire
            .as_ref()
            .and_then(Wire::destination)
            .ok_or(Error::SessionClosed)?;
        let driver = self.server.driver.clone().ok_or(Error::SessionClosed)?;
        let i = self.index(id).ok_or(Error::ResourceNotFound)?;
        let routes = self.server.routes.clone();
        {
            let mut registry = routes.lock().unwrap();
            registry.active.remove(id);
            registry.dynamic.insert(id.into(), destination);
        }
        self.abandoned.insert(id.into());
        let key = id.to_owned();
        Ok((
            self.chats.swap_remove(i),
            Box::pin(async move { driver.await.err().unwrap_or(Error::Disconnected) }),
            Box::new(move || {
                routes.lock().unwrap().dynamic.remove(&key);
            }),
        ))
    }
    #[cfg(feature = "runtimes")]
    pub(crate) fn checkin(&mut self, chat: Conversation) {
        self.abandoned.remove(&chat.opened.id);
        self.chats.push(chat);
    }

    /// Start or resume another thread. Configuration is supplied afresh for each
    /// thread. The executable and negotiated experimental capabilities are fixed.
    pub async fn open(
        &mut self,
        config: Config,
        mode: OpenMode<'_>,
    ) -> Result<OpenedSession, Error> {
        if !self.live() {
            return Err(Error::SessionClosed);
        }
        if config.program != self.program
            || config.environment != self.environment
            || (!self.experimental && config.experimental())
        {
            return Err(Error::Configuration);
        }
        if let OpenMode::RestoreOnly(id) | OpenMode::RestoreOrCreate(id) = mode {
            if self.abandoned.contains(id.trim()) {
                return Err(Error::SessionClosed);
            }
            if self.index(id.trim()).is_some() {
                return Err(Error::SessionAlreadyOpen);
            }
        }
        let params = config.thread_params(&self.cwd)?;
        let mut wire = self.server.endpoint();
        self.server.routes.lock().unwrap().active.clear();
        self.usable = false;
        let outcome = self
            .server
            .drive(async {
                tokio::time::timeout(
                    config.limits.setup,
                    attach(&mut wire, params, config.ephemeral, &self.cwd, mode),
                )
                .await
                .map_err(|_| Error::TimedOut)?
            })
            .await;
        let (opened, model, provider) = match outcome {
            Ok(reply) => reply,
            Err(e) => {
                self.usable = matches!(
                    e,
                    Error::Rpc(_)
                        | Error::MethodNotFound
                        | Error::Cancelled
                        | Error::EmptySessionId
                        | Error::RestoreUnsupported
                        | Error::ResourceNotFound
                );
                return Err(e);
            }
        };
        if self.index(&opened.id).is_some() || self.abandoned.contains(&opened.id) {
            return Err(Error::SessionMismatch);
        }
        let chat = Conversation::attached(config, &self.cwd, wire, opened.clone(), model, provider);
        self.server
            .routes
            .lock()
            .unwrap()
            .listeners
            .insert(opened.id.clone(), chat.events.clone());
        self.chats.push(chat);
        self.usable = true;
        Ok(opened)
    }

    /// Drive the selected thread and the shared transport.
    pub async fn run<T>(
        &mut self,
        id: &str,
        run: impl AsyncFnOnce(&mut Conversation) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.run_many([id], async move |[chat]| run(chat).await)
            .await
    }

    /// Borrow distinct threads in caller order, typically for tokio::join!.
    pub async fn run_many<T, const N: usize>(
        &mut self,
        ids: [&str; N],
        run: impl AsyncFnOnce([&mut Conversation; N]) -> Result<T, Error>,
    ) -> Result<T, Error> {
        if !self.live() {
            return Err(Error::SessionClosed);
        }
        if N == 0 {
            return Err(Error::Configuration);
        }
        let mut indices = [0; N];
        let mut active = HashMap::new();
        for (i, id) in ids.into_iter().enumerate() {
            let index = self.index(id).ok_or(Error::ResourceNotFound)?;
            let destination = self.chats[index]
                .wire
                .as_ref()
                .and_then(Wire::destination)
                .ok_or(Error::SessionClosed)?;
            active.insert(id.to_owned(), destination);
            indices[i] = index;
        }
        let chats = self
            .chats
            .get_disjoint_mut(indices)
            .map_err(|_| Error::SessionAlreadyOpen)?;
        self.server.routes.lock().unwrap().active = active;
        self.server.drive(run(chats)).await
    }

    /// Unsubscribe from the remote thread and release the local route. Does not
    /// archive, delete or close another thread. A failed turn cannot be rebound.
    /// After transport loss this only releases local state, without a remote ACK.
    pub async fn release(&mut self, id: &str) -> Result<(), Error> {
        let index = self.index(id).ok_or(Error::ResourceNotFound)?;
        if self.live() && self.chats[index].wire.is_some() {
            self.run(id, async |chat| chat.close().await).await?;
        }
        let chat = self.chats.swap_remove(index);
        if !chat.ended {
            self.abandoned.insert(chat.opened.id);
        }
        let mut routes = self.server.routes.lock().unwrap();
        routes.active.remove(id);
        routes.listeners.remove(id);
        Ok(())
    }

    /// Stop the process without deleting or archiving any saved threads.
    pub async fn disconnect(self) -> Result<(), Error> {
        drop(self.chats);
        let _ = self.server.stop.send(());
        if let Some(driver) = self.server.driver {
            driver.await?;
        }
        Ok(())
    }
}
