use super::{
    PromptRequest, PromptResponse, Protocol, Runtime, SessionNotification, StopReason, Usage,
    native,
};
use crate::{
    adapters::{events::Subscription, sessions::SessionPage},
    prompt::ContentBlock,
};

use crate::{
    Error, OpenMode, OpenedSession,
    adapters::{codex, stdio},
};
use std::path::Path;

/// Launch a selected executable using conservative defaults. The host must approve
/// the executable, working directory and inherited environment.
pub struct Launch<'a> {
    /// Built-in selected by ID.
    pub runtime: &'static Runtime,
    /// Absolute path to the CLI executable.
    pub program: &'a Path,
    /// Setup, turn and output budgets.
    pub limits: stdio::Limits,
}

impl<'a> Launch<'a> {
    /// Prepare a launch without starting a subprocess.
    pub fn new(runtime: &'static Runtime, program: &'a Path) -> Self {
        Self {
            runtime,
            program,
            limits: Default::default(),
        }
    }

    /// Start one conversation. No automatic installation, login or protocol fallback.
    pub async fn open(self, cwd: &Path, mode: OpenMode<'_>) -> Result<Session, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        if !self.program.is_absolute() {
            return Err(Error::Configuration);
        }
        match self.runtime.protocol {
            Protocol::Acp => {
                let options = self.limits.into();
                self.open_acp(cwd, mode, options, None).await
            }
            Protocol::Codex => {
                let mut config = codex::Config::default();
                config.limits = self.limits;
                self.open_codex(cwd, mode, config).await
            }
            Protocol::Pi | Protocol::Claude => {
                self.open_native(cwd, mode, Default::default()).await
            }
        }
    }
    /// Open Claude or Pi with explicit built-in tools. Only use trusted, isolated workspaces.
    pub async fn open_native(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        tools: super::NativeTools,
    ) -> Result<Session, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        if !self.program.is_absolute()
            || !matches!(self.runtime.protocol, Protocol::Pi | Protocol::Claude)
        {
            return Err(Error::Configuration);
        }
        Ok(Session(Backend::Native(Box::new(
            native::Chat::open(self, cwd, mode, tools, None).await?,
        ))))
    }
    /// Open a new Claude process inheriting the authorized parent's saved history.
    /// Do not treat the new ID as durable until a prompt has completed.
    pub async fn fork_claude(
        self,
        cwd: &Path,
        parent: &str,
        tools: super::NativeTools,
    ) -> Result<Session, Error> {
        if self.runtime.protocol != Protocol::Claude {
            return Err(Error::MethodNotFound);
        }
        if !self.program.is_absolute()
            || parent.len() != 36
            || uuid::Uuid::try_parse(parent).is_err()
        {
            return Err(Error::Configuration);
        }
        let chat =
            native::Chat::open(self, cwd, OpenMode::New, tools, Some(parent.to_owned())).await?;
        Ok(Session(Backend::Native(Box::new(chat))))
    }
    /// Pass trusted MCP descriptors, reviewers and limits. Options override launch limits.
    pub async fn open_acp(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: stdio::SessionOptions,
        method: Option<&str>,
    ) -> Result<Session, Error> {
        self.open_acp_with_services(cwd, mode, options, method, Default::default())
            .await
    }
    /// Open a standard ACP runtime with explicit host-side file or terminal handlers.
    pub async fn open_acp_with_services(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: stdio::SessionOptions,
        method: Option<&str>,
        services: stdio::ClientServices,
    ) -> Result<Session, Error> {
        let conn = self
            .connect_acp(cwd, mode, options, method, services)
            .await?;
        Ok(Session(Backend::Acp(Box::new(conn))))
    }

    /// Keep the ACP connection for direct session operations or conversion to a
    /// SessionGroup. Reject runtimes speaking a different native protocol.
    pub async fn connect_acp(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        options: stdio::SessionOptions,
        method: Option<&str>,
        services: stdio::ClientServices,
    ) -> Result<stdio::Connection, Error> {
        let dialect = self.runtime.dialect.ok_or(Error::Configuration)?;
        stdio::Connection::open_with_services(
            self.runtime.acp_config(self.program)?,
            cwd,
            mode,
            options,
            method,
            services.dialect(dialect),
        )
        .await
    }
    /// Use the selected executable with explicit Codex sandbox, approval, MCP and limit settings.
    pub async fn open_codex(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        config: codex::Config,
    ) -> Result<Session, Error> {
        Ok(Session(Backend::Codex(Box::new(
            self.connect_codex(cwd, mode, config).await?,
        ))))
    }
    /// Keep the native connection to use Codex operations or convert it to a ThreadGroup.
    pub async fn connect_codex(
        self,
        cwd: &Path,
        mode: OpenMode<'_>,
        mut config: codex::Config,
    ) -> Result<codex::Conversation, Error> {
        if self.runtime.protocol != Protocol::Codex || !self.program.is_absolute() {
            return Err(Error::Configuration);
        }
        config.program = self.program.to_owned();
        codex::Conversation::open(config, cwd, mode).await
    }
    fn codex_config(&self) -> codex::Config {
        let mut config = codex::Config::default();
        config.program = self.program.to_owned();
        config.limits = self.limits;
        config
    }

    /// Unarchive an explicitly authorized, listed session on a fresh connection.
    /// No prompt is sent. On ambiguous errors check the archive before retrying.
    pub async fn unarchive_session(
        &self,
        cwd: &Path,
        request: super::UnarchiveSessionRequest,
    ) -> Result<super::UnarchiveSessionResponse, Error> {
        if !cwd.is_absolute() {
            return Err(Error::RelativeDirectory);
        }
        if !self.program.is_absolute() {
            return Err(Error::Configuration);
        }
        let id = request.session_id.0.as_ref();
        if id.trim().is_empty() {
            return Err(Error::EmptySessionId);
        }
        match self.runtime.protocol {
            Protocol::Acp => {
                stdio::unarchive_session(
                    self.runtime.acp_config(self.program)?,
                    cwd,
                    request,
                    self.limits,
                )
                .await
            }
            Protocol::Codex => {
                if request.meta.is_some() {
                    return Err(Error::Configuration);
                }
                let config = self.codex_config();
                codex::unarchive(&config, cwd, id).await?;
                Ok(super::UnarchiveSessionResponse::new())
            }
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Read one page without starting a conversation.
    pub async fn list_sessions(
        &self,
        cwd: &Path,
        archived: bool,
        cursor: Option<&str>,
    ) -> Result<SessionPage, Error> {
        if !self.program.is_absolute() {
            return Err(Error::Configuration);
        }
        match self.runtime.protocol {
            Protocol::Acp => {
                stdio::list_sessions(
                    self.runtime.acp_config(self.program)?,
                    cwd,
                    archived,
                    cursor,
                    self.limits,
                )
                .await
            }
            Protocol::Codex => {
                let config = self.codex_config();
                codex::list_sessions(&config, cwd, archived, cursor).await
            }
            _ => Err(Error::MethodNotFound),
        }
    }
}

#[path = "account.rs"]
mod account;

#[path = "checkpoints.rs"]
mod checkpoints;
pub use checkpoints::{FileCheckpoint, FileRewindResult};

enum Backend {
    Acp(Box<stdio::Connection>),
    Codex(Box<codex::Conversation>),
    Native(Box<native::Chat>),
}

/// One live conversation with ACP-shaped prompts and updates.
#[must_use = "await disconnect to release the agent process"]
pub struct Session(Backend);

/// Adopt an already configured connection without reopening or replaying anything.
impl From<stdio::Connection> for Session {
    fn from(connection: stdio::Connection) -> Self {
        Self(Backend::Acp(Box::new(connection)))
    }
}

impl From<codex::Conversation> for Session {
    fn from(conversation: codex::Conversation) -> Self {
        Self(Backend::Codex(Box::new(conversation)))
    }
}

/// Successful completion retains the original transport's stop information.
#[derive(Debug)]
pub enum Turn {
    /// ACP stop reason.
    Acp(stdio::StopReason),
    /// Codex turn ID.
    Codex(String),
    /// Claude result or Pi settlement.
    Complete,
}

impl Session {
    /// Session and model evidence, without launching probes or changing configuration.
    pub fn capabilities(&self) -> super::CapabilitySnapshot {
        use super::CapabilitySnapshot as Snapshot;
        match &self.0 {
            Backend::Acp(c) => Snapshot::acp(c.conversation()),
            Backend::Codex(c) => Snapshot::codex(c),
            Backend::Native(c) => Snapshot::native(c),
        }
    }

    /// Latest observed children for this parent. Empty when the protocol does not expose them.
    pub fn children(&self) -> Vec<crate::adapters::events::ChildSession> {
        match &self.0 {
            Backend::Acp(c) => c.conversation().children(),
            Backend::Codex(c) => c.children(),
            Backend::Native(c) => c.events.children(),
        }
    }
    /// Last 256 observed Claude tasks. No background reader or remote query.
    pub fn tasks(&self) -> Vec<crate::adapters::events::TaskActivity> {
        match &self.0 {
            Backend::Native(c) => c.events.tasks(),
            _ => Vec::new(),
        }
    }
    /// Session identifier to persist together with the runtime and workspace.
    pub fn opened(&self) -> &OpenedSession {
        match &self.0 {
            Backend::Acp(c) => c.opened(),
            Backend::Codex(c) => c.opened(),
            Backend::Native(c) => &c.opened,
        }
    }

    /// Prepare one invocation. Poll the returned future to start it. Stream text
    /// and structured output via on_update. Dropping the future never resubmits.
    pub fn start_turn(
        &mut self,
        req: PromptRequest,
    ) -> Result<(super::TurnHandle, super::TurnFuture<'_>), Error> {
        self.prepare_turn(req, None)
    }

    /// Use a single-use steering channel allocated before opening the connection.
    /// The returned handle controls the same turn as the original sender.
    pub fn start_turn_with_steering(
        &mut self,
        req: PromptRequest,
        steering: codex::SteeringReceiver,
    ) -> Result<(super::TurnHandle, super::TurnFuture<'_>), Error> {
        self.prepare_turn(req, Some(steering))
    }

    fn prepare_turn(
        &mut self,
        req: PromptRequest,
        steering: Option<codex::SteeringReceiver>,
    ) -> Result<(super::TurnHandle, super::TurnFuture<'_>), Error> {
        use super::execution::{Control, Target};
        if req.session_id.0.as_ref() != self.opened().id {
            return Err(Error::SessionMismatch);
        }
        let (handle, control) = Control::new(&req, self.controls().steer, steering)?;
        let finish = handle.completion(self.events_mut());
        let run = async move {
            let result = match &mut self.0 {
                Backend::Acp(c) => {
                    c.run(async move |chat| control.run(Target::Acp(chat), req).await)
                        .await
                }
                Backend::Codex(c) => control.run(Target::Codex(c), req).await,
                Backend::Native(c) => control.run(Target::Native(c), req).await,
            };
            finish(&result);
            result
        };
        Ok((handle, Box::pin(run)))
    }

    /// Stream one text prompt in order.
    pub async fn prompt(&mut self, text: &str, emit: impl FnMut(&str)) -> Result<Turn, Error> {
        self.prompt_until(text, std::future::pending(), emit).await
    }

    /// A cancelled Claude or Pi prompt discards the process. Remote effects are uncertain.
    pub async fn prompt_until(
        &mut self,
        text: &str,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<Turn, Error> {
        self.prompt_blocks_until(vec![text.to_owned().into()], cancel, emit)
            .await
    }

    /// Send typed content without discarding or reordering unsupported attachments.
    pub async fn prompt_blocks_until(
        &mut self,
        blocks: Vec<ContentBlock>,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<Turn, Error> {
        match &mut self.0 {
            Backend::Acp(c) => c
                .run(async |chat| chat.prompt_blocks_until(blocks, cancel, emit).await)
                .await
                .map(Turn::Acp),
            Backend::Codex(c) => c
                .prompt_blocks_until(blocks, cancel, emit)
                .await
                .map(Turn::Codex),
            Backend::Native(c) => c.prompt(blocks, None, cancel, emit).await.map(|_| {
                if c.reason == StopReason::EndTurn {
                    Turn::Complete
                } else {
                    Turn::Acp(c.reason)
                }
            }),
        }
    }

    /// Steer one active Codex or Pi turn. Create a fresh channel with codex::steering.
    pub async fn prompt_steerable(
        &mut self,
        text: &str,
        receiver: codex::SteeringReceiver,
        cancel: impl Future<Output = ()>,
        emit: impl FnMut(&str),
    ) -> Result<Turn, Error> {
        match &mut self.0 {
            Backend::Codex(c) => c
                .prompt_steerable(text, receiver, cancel, emit)
                .await
                .map(Turn::Codex),
            Backend::Native(c) if c.pi => {
                c.prompt(vec![text.to_owned().into()], Some(receiver), cancel, emit)
                    .await?;
                Ok(if c.reason == StopReason::EndTurn {
                    Turn::Complete
                } else {
                    Turn::Acp(c.reason)
                })
            }
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Observe activity without text or raw tool payloads.
    pub fn subscribe(&self) -> Subscription {
        match &self.0 {
            Backend::Acp(c) => c.conversation().subscribe(),
            Backend::Codex(c) => c.subscribe(),
            Backend::Native(c) => c.events.subscribe(),
        }
    }
    /// Replace the synchronous live ACP update sink. Do not block it or log private content.
    pub fn on_update(&mut self, send: impl Fn(SessionNotification) + Send + Sync + 'static) {
        let id = self.opened().id.clone();
        self.events_mut().on_update(id, send);
    }
    /// Replace the opt-in synchronous observer for live updates and sensitive tool data.
    /// Keep it nonblocking. See [super::NativePayload] for scope and completion semantics.
    pub fn on_native_event(
        &mut self,
        send: impl Fn(super::NativeEvent<'_>) + Send + Sync + 'static,
    ) {
        let protocol = match &self.0 {
            Backend::Acp(_) => Protocol::Acp,
            Backend::Codex(_) => Protocol::Codex,
            Backend::Native(c) if c.pi => Protocol::Pi,
            Backend::Native(_) => Protocol::Claude,
        };
        self.events_mut().observer = Some(super::NativeSink {
            session: self.opened().id.clone(),
            protocol,
            send: std::sync::Arc::new(send),
        });
    }
    fn events_mut(&mut self) -> &mut crate::adapters::events::Events {
        match &mut self.0 {
            Backend::Acp(c) => c.conversation_mut().events_mut(),
            Backend::Codex(c) => &mut c.events,
            Backend::Native(c) => &mut c.events,
        }
    }
    /// Run an ACP-shaped turn locally. Attach on_update first for streamed content.
    /// Only confirmed cancellation becomes a cancelled stop reason.
    pub async fn prompt_acp(
        &mut self,
        request: PromptRequest,
        cancel: impl Future<Output = ()>,
    ) -> Result<PromptResponse, Error> {
        if request.session_id.0.as_ref() != self.opened().id {
            return Err(Error::SessionMismatch);
        }
        if request.meta.is_some() {
            return Err(Error::Configuration);
        }
        let reason = match self
            .prompt_blocks_until(request.prompt, cancel, |_| {})
            .await
        {
            Ok(Turn::Acp(reason)) => reason,
            Ok(_) => StopReason::EndTurn,
            Err(Error::Cancelled) => return Ok(PromptResponse::new(StopReason::Cancelled)),
            Err(e) => return Err(e),
        };
        Ok(match &self.0 {
            Backend::Acp(c) => c.conversation().prompt_response(reason),
            Backend::Codex(c) => codex_response(c, reason),
            Backend::Native(c) => PromptResponse::new(reason).usage(c.usage.clone()),
        })
    }
    /// Borrow the connection for agent-specific operations using Connection::run.
    pub fn acp_mut(&mut self) -> Option<&mut stdio::Connection> {
        if let Backend::Acp(c) = &mut self.0 {
            Some(c)
        } else {
            None
        }
    }
    /// Access native history, steering, rollback, account and model settings.
    pub fn codex_mut(&mut self) -> Option<&mut codex::Conversation> {
        if let Backend::Codex(c) = &mut self.0 {
            Some(c)
        } else {
            None
        }
    }
    /// Finish the local process without requesting remote deletion.
    pub async fn disconnect(self) -> Result<(), Error> {
        match self.0 {
            Backend::Acp(c) => c.disconnect().await,
            Backend::Codex(c) => c.disconnect().await,
            Backend::Native(c) => c.disconnect().await,
        }
    }
}

pub(super) fn codex_response(c: &codex::Conversation, reason: StopReason) -> PromptResponse {
    PromptResponse::new(reason).usage(UsageSnapshot::codex(c).turn)
}

use agent_client_protocol::v1::schema::Cost;

/// Latest known counters. Never add the snapshots or cache/reasoning subsets together.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct UsageSnapshot {
    /// Proven complete turn, including all measured steps.
    pub turn: Option<Usage>,
    /// Provider's cumulative session counters.
    pub session: Option<Usage>,
    /// Token counts with no unambiguous interval (including ACP v1).
    pub unscoped: Option<Usage>,
    /// Explicit context usage and limit. Never inferred from token spending.
    pub context: Option<(u64, u64)>,
    /// Model capacity even if current occupancy is unknown.
    pub context_limit: Option<u64>,
    /// Latest model invocation, potentially one of many.
    pub last_call: Option<codex::Tokens>,
    /// ACP usage_update cumulative cost, with original currency or credits.
    pub session_cost: Option<Cost>,
    /// Reported amount whose time interval is not established.
    pub unscoped_cost: Option<Cost>,
}
impl UsageSnapshot {
    pub(super) fn acp(c: &stdio::Conversation) -> Self {
        Self {
            unscoped: c.token_usage().cloned(),
            context: c.context_usage(),
            context_limit: c.context_usage().map(|x| x.1),
            session_cost: c.session_cost().cloned(),
            ..Self::default()
        }
    }
    pub(super) fn codex(c: &codex::Conversation) -> Self {
        let counts = |t: &codex::Tokens, delta| {
            Usage::new(t.total_tokens, t.input_tokens, t.output_tokens)
                .thought_tokens(t.reasoning_output_tokens)
                .cached_read_tokens(t.cached_input_tokens)
                .cached_write_tokens(
                    c.reported_cache_write(delta)
                        .then_some(t.cache_write_input_tokens),
                )
        };
        let u = c.token_usage();
        Self {
            turn: c.turn_usage().map(|t| counts(&t, true)),
            session: u.map(|t| counts(&t.total, false)),
            last_call: u.map(|t| t.last.clone()),
            context_limit: u.and_then(|t| t.model_context_window),
            ..Self::default()
        }
    }
    pub(super) fn native(c: &native::Chat) -> Self {
        Self {
            turn: c.usage.clone(),
            unscoped_cost: c.cost_usd.map(|n| Cost::new(n, "USD")),
            ..Self::default()
        }
    }
}
impl Session {
    /// Read the latest observed usage without sending any requests.
    pub fn usage_snapshot(&self) -> UsageSnapshot {
        match &self.0 {
            Backend::Acp(c) => UsageSnapshot::acp(c.conversation()),
            Backend::Codex(c) => UsageSnapshot::codex(c),
            Backend::Native(c) => UsageSnapshot::native(c),
        }
    }
}

#[path = "controls.rs"]
mod controls;
pub use controls::Controls;
