//! Session-scoped, opt-in ACP client services. No implicit filesystem or shell access.
use agent_client_protocol::{Error, JsonRpcRequest, JsonRpcResponse, Responder, v1::schema::*};
use serde_json::Value;
use std::{collections::HashMap, pin::Pin};

type Response = Pin<Box<dyn Future<Output = Result<Value, Error>> + Send>>;
type Handler = Box<dyn Fn(&Value) -> Response + Send + Sync>;
type NoticeHandler = Box<dyn Fn(&Notice) + Send + Sync>;
type TitleHandler = Box<dyn Fn(&str, Option<&str>) + Send + Sync>;
type ThoughtHandler = Box<dyn Fn(&str) + Send + Sync>;
type DiffHandler = Box<dyn Fn(ToolDiffSnapshot<'_>) + Send + Sync>;

/// Explicitly requested ACP file content for a single live tool call.
/// Paths, text and SDK metadata are private, untrusted display data.
pub struct ToolDiffSnapshot<'a> {
    /// Session to which the live stream belongs.
    pub session_id: &'a SessionId,
    /// Native tool call ID within this session.
    pub tool_call_id: &'a ToolCallId,
    /// Ordered SDK diffs. Replace any previous diffs, even when empty.
    pub diffs: Vec<&'a Diff>,
}

/// Register handlers for one connection. The host must validate paths, commands, terminal
/// ownership and limits, and release its resources on cancellation or disconnect.
/// Register all five terminal methods together. No handler runs during replay or cleanup.
#[derive(Default)]
pub struct ClientServices {
    #[cfg(feature = "runtimes")]
    pub(crate) initial: Option<Box<(crate::Method, NewSessionRequest)>>,
    pub(super) dialect: super::Dialect,
    pub(super) notices: Option<NoticeHandler>,
    pub(super) titles: Option<TitleHandler>,
    pub(super) thoughts: Option<ThoughtHandler>,
    pub(super) diffs: Option<DiffHandler>,
    pub(super) plan: Option<super::extensions::PlanHandler>,
    pub(super) questions: Option<super::extensions::Questions>,
    provider: Option<ProviderAction>,
    handlers: HashMap<&'static str, Handler>,
}
enum ProviderAction {
    Set(SetProviderRequest),
    Disable(DisableProviderRequest),
}
impl ClientServices {
    /// Live title updates scoped to this native session. Omitted fields do
    /// nothing, explicit null clears the title. Never broadcast title text.
    pub fn on_session_title(
        mut self,
        send: impl Fn(&str, Option<&str>) + Send + Sync + 'static,
    ) -> Self {
        self.titles = Some(Box::new(send));
        self
    }

    pub(super) fn observe_title(&self, id: &SessionId, update: &SessionUpdate) {
        use agent_client_protocol::schema::MaybeUndefined;
        if let (SessionUpdate::SessionInfoUpdate(info), Some(send)) = (update, &self.titles) {
            match &info.title {
                MaybeUndefined::Value(title) => send(&id.0, Some(title)),
                MaybeUndefined::Null => send(&id.0, None),
                _ => {}
            }
        }
    }

    /// Observe only text explicitly published as a live ACP agent thought.
    /// This stream is separate from assistant output, SDK metadata and replay.
    pub fn on_agent_thought(mut self, send: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.thoughts = Some(Box::new(send));
        self
    }

    /// Observe live ACP diffs synchronously. Tool updates omitting content leave
    /// the snapshot unchanged. This grants no permission to read or write files.
    pub fn on_tool_diffs(
        mut self,
        send: impl Fn(ToolDiffSnapshot<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.diffs = Some(Box::new(send));
        self
    }
    pub(super) fn observe_diffs(&self, session_id: &SessionId, update: &SessionUpdate) {
        let Some(send) = &self.diffs else { return };
        let (tool_call_id, content, replacement) = match update {
            SessionUpdate::ToolCall(call) => (&call.tool_call_id, &call.content, false),
            SessionUpdate::ToolCallUpdate(call) if let Some(content) = &call.fields.content => {
                (&call.tool_call_id, content, true)
            }
            _ => return,
        };
        let diffs: Vec<_> = content
            .iter()
            .filter_map(|block| match block {
                ToolCallContent::Diff(diff) => Some(diff),
                _ => None,
            })
            .collect();
        if (replacement || !diffs.is_empty()) && !tool_call_id.0.trim().is_empty() {
            send(ToolDiffSnapshot {
                session_id,
                tool_call_id,
                diffs,
            });
        }
    }
    pub(super) fn changes_provider(&self) -> bool {
        self.provider.is_some()
    }
    /// Advertise session notices and present each live notice during a prompt.
    /// The plain text is untrusted. Keep this callback nonblocking.
    pub fn on_notice(mut self, send: impl Fn(&Notice) + Send + Sync + 'static) -> Self {
        self.notices = Some(Box::new(send));
        self
    }
    /// Set the dialect before advertising vendor metadata on this connection.
    pub fn dialect(mut self, dialect: super::Dialect) -> Self {
        self.dialect = dialect;
        self
    }
    /// Configure one provider on this connection before opening. The selected agent receives
    /// the full header map. Only pass trusted endpoints and credentials for that agent.
    pub fn with_provider(mut self, request: SetProviderRequest) -> Self {
        self.provider = Some(ProviderAction::Set(request));
        self
    }
    /// Disable one optional provider before opening. Replaces any previous provider action.
    pub fn disable_provider(mut self, id: &str) -> Self {
        self.provider = Some(ProviderAction::Disable(DisableProviderRequest::new(
            id.to_owned(),
        )));
        self
    }
    pub(super) async fn configure(
        &mut self,
        cx: &agent_client_protocol::v1::ConnectionTo<agent_client_protocol::Agent>,
        info: &InitializeResponse,
    ) -> Result<(), crate::Error> {
        use crate::{Error, adapters::acp_v1::classify};
        let Some(action) = self.provider.take() else {
            return Ok(());
        };
        let list = super::account::providers(cx, info).await?;
        let id = match &action {
            ProviderAction::Set(r) => &r.provider_id,
            ProviderAction::Disable(r) => &r.provider_id,
        };
        let mut matches = list.iter().filter(|p| &p.provider_id == id);
        let p = matches.next().ok_or(Error::Configuration)?;
        if id.0.trim().is_empty() || matches.next().is_some() {
            return Err(Error::Configuration);
        }
        match action {
            ProviderAction::Disable(r) if !p.required => {
                cx.send_request(r).block_task().await.map_err(classify)?;
            }
            ProviderAction::Set(r) if p.supported.contains(&r.api_type) => {
                let url = url::Url::parse(&r.base_url).map_err(|_| Error::Configuration)?;
                if !matches!(url.scheme(), "http" | "https")
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || r.headers.iter().any(|(k, v)| {
                        http::HeaderName::try_from(k).is_err()
                            || http::HeaderValue::try_from(v).is_err()
                    })
                {
                    return Err(Error::Configuration);
                }
                cx.send_request(r).block_task().await.map_err(classify)?;
            }
            _ => return Err(Error::Configuration),
        }
        Ok(())
    }
    fn register<R, F>(
        mut self,
        method: &'static str,
        handler: impl Fn(R) -> F + Send + Sync + 'static,
    ) -> Self
    where
        R: JsonRpcRequest,
        F: Future<Output = Result<R::Response, Error>> + Send + 'static,
    {
        self.handlers.insert(
            method,
            Box::new(move |params| {
                let task = R::parse_message(method, params).map(&handler);
                Box::pin(async move { task?.await?.into_json(method) })
            }),
        );
        self
    }
    /// Handle `fs/read_text_file` during a live turn. Return a sanitized protocol error on denial.
    pub fn read_text_file<F>(
        self,
        handler: impl Fn(ReadTextFileRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<ReadTextFileResponse, Error>> + Send + 'static,
    {
        self.register("fs/read_text_file", handler)
    }
    /// Handle `fs/write_text_file` during a live turn. Return a sanitized protocol error on denial.
    pub fn write_text_file<F>(
        self,
        handler: impl Fn(WriteTextFileRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<WriteTextFileResponse, Error>> + Send + 'static,
    {
        self.register("fs/write_text_file", handler)
    }
    /// Handle `terminal/create` during a live turn. Return a sanitized protocol error on denial.
    pub fn create_terminal<F>(
        self,
        handler: impl Fn(CreateTerminalRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<CreateTerminalResponse, Error>> + Send + 'static,
    {
        self.register("terminal/create", handler)
    }
    /// Handle `terminal/output` during a live turn. Return a sanitized protocol error on denial.
    pub fn terminal_output<F>(
        self,
        handler: impl Fn(TerminalOutputRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<TerminalOutputResponse, Error>> + Send + 'static,
    {
        self.register("terminal/output", handler)
    }
    /// Handle `terminal/wait_for_exit` during a live turn. Return a sanitized protocol error on denial.
    pub fn wait_for_terminal_exit<F>(
        self,
        handler: impl Fn(WaitForTerminalExitRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<WaitForTerminalExitResponse, Error>> + Send + 'static,
    {
        self.register("terminal/wait_for_exit", handler)
    }
    /// Handle `terminal/kill` during a live turn. Return a sanitized protocol error on denial.
    pub fn kill_terminal<F>(
        self,
        handler: impl Fn(KillTerminalRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<KillTerminalResponse, Error>> + Send + 'static,
    {
        self.register("terminal/kill", handler)
    }
    /// Handle `terminal/release` during a live turn. Return a sanitized protocol error on denial.
    pub fn release_terminal<F>(
        self,
        handler: impl Fn(ReleaseTerminalRequest) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = Result<ReleaseTerminalResponse, Error>> + Send + 'static,
    {
        self.register("terminal/release", handler)
    }
    pub(super) fn capabilities(&self) -> Result<ClientCapabilities, crate::Error> {
        let terminal = self
            .handlers
            .keys()
            .filter(|method| method.starts_with("terminal/"))
            .count();
        if terminal != 0 && terminal != 5 {
            return Err(crate::Error::Configuration);
        }
        let fs = FileSystemCapabilities::new()
            .read_text_file(self.handlers.contains_key("fs/read_text_file"))
            .write_text_file(self.handlers.contains_key("fs/write_text_file"));
        let mut caps = ClientCapabilities::new();
        caps.meta = self.dialect.client_metadata();
        let session = ClientSessionCapabilities::new()
            .notices(self.notices.as_ref().map(|_| NoticeCapabilities::new()))
            .config_options(
                SessionConfigOptionsCapabilities::new()
                    .boolean(BooleanConfigOptionCapabilities::new()),
            )
            .cursors(SessionCursorsCapabilities::new())
            .rewind(SessionRewindCapabilities::new())
            .compaction(CompactionCapabilities::new())
            .prompt_suggestions(PromptSuggestionsCapabilities::new());
        Ok(caps
            .fs(fs)
            .terminal(terminal == 5)
            .session(session)
            .plan(PlanCapabilities::new()))
    }
    pub(super) async fn handle(
        &self,
        session: &str,
        method: &str,
        params: &Value,
        reply: Responder,
    ) -> Result<(), Error> {
        let Some(handler) = self.handlers.get(method) else {
            return reply.respond_with_error(Error::method_not_found());
        };
        if params["sessionId"] != session {
            return reply.respond_with_error(Error::invalid_params());
        }
        let signal = reply.cancellation();
        let result = tokio::select! {
            biased;
            _=signal.cancelled()=>Err(Error::internal_error()),
            result=handler(params)=>result,
        };
        reply.respond_with_result(result)
    }
}
