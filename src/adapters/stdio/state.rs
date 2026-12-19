use super::Conversation;
use crate::adapters::events::{Events, SessionEvent, Subscription};
use crate::{Error, adapters::acp_v1::classify};
pub use agent_client_protocol::v1::schema::{
    AvailableCommand, SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory,
    SessionConfigOptionValue, SessionConfigSelectOptions, ToolCallStatus, ToolKind, Usage,
};
use agent_client_protocol::v1::schema::{SessionUpdate, SetSessionConfigOptionRequest};
use tokio::time::timeout;

/// One live tool event. Update fields may be absent. Raw input and output are excluded.
pub struct ToolEvent {
    /// Correlation ID within this session.
    pub id: String,
    /// False for the initial call, true for subsequent patches.
    pub update: bool,
    /// Structured tool name, when supplied.
    pub name: Option<String>,
    /// Agent-reported category.
    pub kind: Option<ToolKind>,
    /// Agent-reported progress.
    pub status: Option<ToolCallStatus>,
}

#[derive(Default)]
pub(super) struct State {
    pub cursors: super::cursor::Cursors,
    pub modes: super::modes::Modes,
    pub options: Vec<SessionConfigOption>,
    pub usage: Option<Usage>,
    pub reply_meta: Option<agent_client_protocol::v1::schema::Meta>,
    pub events: Events,
    pub dialect: super::Dialect,
    compaction_sequence: u64,
    pub commands: Option<Vec<AvailableCommand>>,
    pub cost: Option<agent_client_protocol::v1::schema::Cost>,
    pub context: Option<(u64, u64)>,
    selected: std::collections::BTreeSet<String>,
    sink: Option<Box<dyn FnMut(ToolEvent) + Send + Sync>>,
}
impl State {
    pub fn begin_turn(&mut self) {
        self.usage = None;
        self.reply_meta = None;
        self.compaction_sequence += 1;
    }

    pub fn vendor_notice(&mut self, notice: crate::adapters::events::Notice) {
        use crate::adapters::events::Notice;
        use agent_client_protocol::v1::schema::CompactionStatus;
        let status = match notice {
            Notice::Compacting => CompactionStatus::InProgress,
            Notice::Compacted => CompactionStatus::Completed,
            Notice::CompactionFailed => CompactionStatus::Failed,
            _ => return self.events.publish(SessionEvent::Notice(notice)),
        };
        // OpenCode markers carry no ID. Pair them only within this live turn.
        let id = format!("opencode-{}", self.compaction_sequence);
        if status != CompactionStatus::InProgress {
            self.compaction_sequence += 1;
        }
        self.events.compaction(&id, status, None);
    }

    pub fn restored(&mut self, options: &[SessionConfigOption]) -> Result<(), Error> {
        for id in &self.selected {
            let before = match option(&self.options, id)? {
                SessionConfigKind::Boolean(b) => SessionConfigOptionValue::boolean(b.current_value),
                SessionConfigKind::Select(s) => {
                    SessionConfigOptionValue::value_id(s.current_value.clone())
                }
                _ => return Err(Error::Configuration),
            };
            if !accepts(option(options, id)?, &before, true) {
                return Err(Error::Configuration);
            }
        }
        self.cursors.clear();
        self.options = options.to_vec();
        self.context = None;
        self.cost = None;
        self.commands = None;
        self.usage = None;
        Ok(())
    }

    fn commands(&mut self, commands: Vec<AvailableCommand>) {
        let count = commands.len();
        self.commands = Some(commands);
        self.events.publish(SessionEvent::CommandsChanged { count });
    }
    pub fn update(&mut self, update: SessionUpdate) {
        self.dialect.observe(&update, &self.events);
        if matches!(
            update,
            SessionUpdate::AvailableCommandsUpdate(_)
                | SessionUpdate::CursorUpdate(_)
                | SessionUpdate::SessionRewound(_)
                | SessionUpdate::SessionInfoUpdate(_)
                | SessionUpdate::PromptSuggestionsUpdate(_)
                | SessionUpdate::Plan(_)
                | SessionUpdate::PlanUpdate(_)
                | SessionUpdate::PlanRemoved(_)
                | SessionUpdate::CurrentModeUpdate(_)
                | SessionUpdate::ConfigOptionUpdate(_)
                | SessionUpdate::CompactionUpdate(_)
                | SessionUpdate::CompactionSummaryChunk(_)
                | SessionUpdate::Notice(_)
        ) {
            self.events.update(|| update.clone());
        }
        let event = match update {
            SessionUpdate::AvailableCommandsUpdate(snapshot) => {
                self.commands(snapshot.available_commands);
                return;
            }
            SessionUpdate::CursorUpdate(u) => {
                self.cursors.update(u);
                return;
            }
            SessionUpdate::SessionRewound(_) => {
                self.cursors.clear();
                self.context = None;
                self.cost = None;
                self.usage = None;
                return;
            }
            SessionUpdate::CurrentModeUpdate(change) => {
                self.modes.changed(change.current_mode_id);
                self.events.publish(SessionEvent::ConfigChanged);
                return;
            }
            SessionUpdate::ConfigOptionUpdate(c) => {
                self.options = c.config_options;
                self.events.publish(SessionEvent::ConfigChanged);
                return;
            }
            SessionUpdate::UsageUpdate(u) => {
                self.context = Some((u.used, u.size));
                self.cost = u.cost.clone();
                self.events.usage(u);
                return;
            }
            SessionUpdate::ToolCall(ref t) => ToolEvent {
                id: t.tool_call_id.to_string(),
                update: false,
                name: t.name.clone(),
                kind: Some(t.kind),
                status: Some(t.status),
            },
            SessionUpdate::ToolCallUpdate(ref t) => ToolEvent {
                id: t.tool_call_id.to_string(),
                update: true,
                name: t.fields.name.clone(),
                kind: t.fields.kind,
                status: t.fields.status,
            },
            _ => return,
        };
        self.events.tool(
            event.id.clone(),
            event.name.as_deref(),
            event.kind,
            !event.update,
            event.status,
            #[cfg(feature = "runtimes")]
            crate::adapters::runtime::ToolPayload::Acp(&update),
        );
        if let Some(sink) = &mut self.sink {
            sink(event);
        }
    }
}

fn option<'a>(
    options: &'a [SessionConfigOption],
    id: &str,
) -> Result<&'a SessionConfigKind, Error> {
    let mut matches = options.iter().filter(|o| o.id.0.as_ref() == id);
    let opt = matches.next().ok_or(Error::Configuration)?;
    if id.trim().is_empty() || matches.next().is_some() {
        return Err(Error::Configuration);
    }
    Ok(&opt.kind)
}

fn accepts(kind: &SessionConfigKind, value: &SessionConfigOptionValue, confirmed: bool) -> bool {
    match kind {
        SessionConfigKind::Boolean(b) => value
            .as_bool()
            .is_some_and(|v| !confirmed || v == b.current_value),
        SessionConfigKind::Select(s) => value.as_value_id().is_some_and(|v| {
            if confirmed {
                return v == &s.current_value;
            }
            match &s.options {
                SessionConfigSelectOptions::Ungrouped(items) => items.iter().any(|o| o.value == *v),
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|g| &g.options)
                    .any(|o| o.value == *v),
                #[allow(unreachable_patterns)]
                _ => false,
            }
        }),
        _ => false,
    }
}
impl Conversation {
    /// Observe subsequent live activity. Each call creates an independent receiver.
    pub fn subscribe(&self) -> Subscription {
        self.host.state.events.subscribe()
    }
    /// Last complete command list. None means that the agent has not announced one.
    pub fn available_commands(&self) -> Option<&[AvailableCommand]> {
        self.host.state.commands.as_deref()
    }
    /// Latest full option set, including model and reasoning choices reported by this agent.
    pub fn config_options(&self) -> &[SessionConfigOption] {
        &self.host.state.options
    }
    /// Set an advertised choice or boolean, checking the reply before allowing reuse.
    pub async fn set_config_option(
        &mut self,
        id: &str,
        value: impl Into<SessionConfigOptionValue>,
    ) -> Result<(), Error> {
        let value = value.into();
        if !accepts(option(self.config_options(), id)?, &value, false) {
            return Err(Error::Configuration);
        }
        let route = self.route.take().ok_or(Error::SessionClosed)?;
        let stream = &route.stream;
        let request = SetSessionConfigOptionRequest::new(
            stream.session_id().clone(),
            id.to_owned(),
            value.clone(),
        );
        let reply = timeout(
            self.limits.setup,
            stream.connection().send_request(request).block_task(),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(classify)?;
        self.host.state.options = reply.config_options;
        if !accepts(option(self.config_options(), id)?, &value, true) {
            return Err(Error::Configuration);
        }
        self.host.state.selected.insert(id.to_owned());
        self.host.state.events.publish(SessionEvent::ConfigChanged);
        self.route = Some(route);
        Ok(())
    }
    /// Most recent live context occupancy (used tokens, capacity).
    pub fn context_usage(&self) -> Option<(u64, u64)> {
        self.host.state.context
    }
    /// Last reported cumulative session cost and its original unit.
    pub fn session_cost(&self) -> Option<&agent_client_protocol::v1::schema::Cost> {
        self.host.state.cost.as_ref()
    }
    /// Latest usage snapshot supplied by a prompt response. Never summed locally.
    pub fn token_usage(&self) -> Option<&Usage> {
        self.host.state.usage.as_ref()
    }
    /// Observe live tool metadata in arrival order. Keep this callback nonblocking.
    pub fn on_tool_event(&mut self, sink: impl FnMut(ToolEvent) + Send + Sync + 'static) {
        self.host.state.sink = Some(Box::new(sink));
    }
}
