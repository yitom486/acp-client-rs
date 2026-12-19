//! Evidence for host controls. This is neither authorization nor a guarantee of success.
use super::{Controls, Dialect, Protocol, Runtime, native};
use crate::adapters::{codex, stdio};
use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOptionCategory as Category, SessionConfigSelectOptions,
};
use std::collections::BTreeMap;

/// Runtime operation or observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Feature {
    /// Create a fresh session.
    New,
    /// Strict resume without history replay.
    Resume,
    /// Explicit session/load.
    Load,
    /// Enumerate persisted sessions.
    List,
    /// Protocol close or unsubscribe.
    Close,
    /// Branch history, including the separate Claude process API.
    Fork,
    /// Conversation rewind, excluding filesystem-only checkpoints.
    Rewind,
    /// Context compaction.
    Compact,
    /// Archive the session.
    Archive,
    /// Permanent deletion.
    Delete,
    /// Discover model choices.
    Models,
    /// Change the active model.
    SelectModel,
    /// Read reasoning configuration.
    Thinking,
    /// Change reasoning configuration.
    SetThinking,
    /// Switch standard ACP modes.
    Mode,
    /// Dynamic ACP configuration.
    Config,
    /// Discover slash commands.
    Commands,
    /// Image content blocks.
    Image,
    /// Audio content blocks.
    Audio,
    /// Direct filesystem path input.
    File,
    /// URI resource links.
    ResourceLink,
    /// Embedded resource blocks.
    EmbeddedResource,
    /// Append to the active turn.
    Steer,
    /// Submit an independently tracked next turn to a native queue.
    NativeQueue,
    /// Read pending native submissions.
    QueueList,
    /// Remove a pending submission.
    QueueCancel,
    /// Interrupt active work.
    Cancel,
    /// Observe a terminal cancellation.
    CancelConfirmation,
    /// Review tool requests.
    Approval,
    /// Dedicated interactive question callback.
    Questions,
    /// Structured elicitation callback.
    Forms,
    /// Configure MCP in this binding. Pi uses a trusted profile, not ACP descriptors.
    Mcp,
    /// Verify required tools.
    McpDiscovery,
    /// Read token snapshots.
    Tokens,
    /// Exact current context usage.
    Context,
    /// Read reported charges.
    Cost,
    /// Query authentication status.
    Auth,
    /// Query account quota.
    Quota,
    /// Native code mode control.
    CodeMode,
    /// Native programmatic tool calling control.
    Ptc,
    /// Discover a native skill catalog.
    Skills,
    /// Read saved history.
    History,
    /// Preview or restore file changes.
    FileCheckpoint,
    /// Host opted in to receiving file details when the peer supplies them.
    ToolDiffs,
    /// Observe Claude task updates. Does not grant task control.
    TaskActivity,
}
use Feature::*;

/// Missing evidence is distinct from a negative answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Support {
    /// Explicit support or local prerequisite met.
    Yes,
    /// Explicitly absent or disabled.
    No,
    /// Not negotiated, not reported, or ambiguous.
    #[default]
    Unknown,
}
impl From<bool> for Support {
    fn from(value: bool) -> Self {
        if value { Self::Yes } else { Self::No }
    }
}
/// Separate adapter, peer and current session evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capability {
    /// This client implements a route for the selected protocol.
    pub implemented: bool,
    /// Agent-advertised evidence. Native projections do not count as declarations.
    pub declared: Support,
    /// Current local availability, subject to remote refusal and authorization.
    pub available: Support,
}
/// A point-in-time view. Query again after updates, model changes or reconnection.
#[derive(Clone, Debug)]
pub struct CapabilitySnapshot {
    /// Native wire protocol.
    pub protocol: Protocol,
    /// Selected model or next-turn override.
    pub model: Option<String>,
    /// Last reported or explicitly configured reasoning level or budget.
    pub thinking: Option<String>,
    /// Explicit level catalog, if reported.
    pub thinking_choices: Option<Vec<String>>,
    /// Observed command names. None means no catalog received.
    pub commands: Option<Vec<String>>,
    /// Current mode when unambiguous.
    pub mode: Option<String>,
    /// Mode IDs from the current config or legacy ACP mode list.
    pub mode_choices: Option<Vec<String>>,
    /// Cached model IDs, without forcing a catalog query.
    pub model_choices: Option<Vec<String>>,
    /// ACP options, including actual IDs and category metadata.
    pub config: Vec<stdio::SessionConfigOption>,
    dialect: Option<Dialect>,
    evidence: BTreeMap<Feature, (Support, Support)>,
    live: bool,
}
impl Runtime {
    /// Inspect protocol routes without launching, probing, or inferring handshake results.
    pub fn capabilities(&self) -> CapabilitySnapshot {
        CapabilitySnapshot::new(self.protocol, self.dialect)
    }

    /// Project a real ACP initialize response from stdio::probe without a session.
    /// A declaration alone does not establish current model availability.
    pub fn negotiated_capabilities(
        &self,
        agent: &super::AgentCapabilities,
    ) -> Result<CapabilitySnapshot, crate::Error> {
        if self.protocol != Protocol::Acp {
            return Err(crate::Error::MethodNotFound);
        }
        let mut snapshot = self.capabilities();
        snapshot.handshake(agent, false);
        Ok(snapshot)
    }
}
impl CapabilitySnapshot {
    fn new(protocol: Protocol, dialect: Option<Dialect>) -> Self {
        Self {
            protocol,
            dialect,
            model: None,
            thinking: None,
            thinking_choices: None,
            commands: None,
            mode: None,
            mode_choices: None,
            model_choices: None,
            config: vec![],
            evidence: BTreeMap::new(),
            live: true,
        }
    }
    /// Query any feature without performing I/O.
    pub fn get(&self, f: Feature) -> Capability {
        use Protocol::*;
        let implemented = match f {
            NativeQueue | File | CodeMode | Ptc => false,
            QueueList | QueueCancel | Skills | History => self.protocol == Codex,
            FileCheckpoint | TaskActivity => self.protocol == Claude,
            ToolDiffs => matches!(self.protocol, Acp | Codex),
            Load | Mode | Config | Audio | ResourceLink | EmbeddedResource | Context => {
                self.protocol == Acp || (f == Audio && self.protocol == Codex)
            }
            Mcp => true,
            McpDiscovery => self.protocol != Pi,
            List | Close | Rewind | Archive | Delete | Forms | Auth | Quota => {
                matches!(self.protocol, Acp | Codex)
            }
            Questions => self.protocol == Codex || self.dialect == Some(Dialect::Cursor),
            Approval | Fork => self.protocol != Pi,
            Steer => matches!(self.protocol, Codex | Pi),
            Compact => {
                self.protocol != Acp
                    || matches!(self.dialect, Some(Dialect::OpenCode | Dialect::Antigravity))
            }
            Commands => self.protocol != Codex,
            Cost => matches!(self.protocol, Acp | Claude),
            New | Resume | Models | SelectModel | Thinking | SetThinking | Image | Cancel
            | CancelConfirmation | Tokens => true,
        };
        let (declared, available) = self.evidence.get(&f).copied().unwrap_or_default();
        Capability {
            implemented,
            declared,
            available: if implemented && self.live {
                available
            } else {
                Support::No
            },
        }
    }
    fn advertised(&mut self, f: Feature, value: bool) {
        self.evidence.insert(f, (value.into(), value.into()));
    }
    fn local(&mut self, f: Feature, value: bool) {
        self.evidence.entry(f).or_default().1 = value.into();
    }
    pub(super) fn with_native_observer(mut self, enabled: bool) -> Self {
        if enabled && matches!(self.protocol, Protocol::Acp | Protocol::Codex) {
            self.local(ToolDiffs, true);
        }
        self
    }
    fn attached(&mut self, live: bool) {
        self.live = live;
        for f in [New, Cancel, CancelConfirmation] {
            self.local(f, true);
        }
    }
    fn handshake(&mut self, a: &super::AgentCapabilities, attached: bool) {
        let life = &a.session_capabilities;
        let p = &a.prompt_capabilities;
        for (f, v) in [
            (Resume, life.resume.is_some()),
            (Load, a.load_session),
            (List, life.list.is_some()),
            (Close, life.close.is_some()),
            (Fork, life.fork.is_some()),
            (Archive, life.archive.is_some()),
            (Delete, life.delete.is_some()),
            (Image, p.image),
            (Audio, p.audio),
            (EmbeddedResource, p.embedded_context),
            (Auth, a.auth.status.is_some()),
            (Quota, a.quota.is_some()),
        ] {
            let available = if v && !attached {
                Support::Unknown
            } else {
                v.into()
            };
            self.evidence.insert(f, (v.into(), available));
        }
    }
    pub(super) fn acp(c: &stdio::Conversation) -> Self {
        let mut s = Self::new(Protocol::Acp, Some(c.dialect()));
        s.attached(c.is_attached());
        s.handshake(&c.info().agent_capabilities, true);
        s.config = c.config_options().to_vec();
        (s.model, s.model_choices) = selection(c, Category::Model);
        (s.thinking, s.thinking_choices) = selection(c, Category::ThoughtLevel);
        (s.mode, s.mode_choices) = selection(c, Category::Mode);
        if let Some(m) = c.session_modes() {
            s.mode = Some(m.current_mode_id.to_string());
            s.mode_choices = Some(m.available_modes.iter().map(|m| m.id.to_string()).collect());
        }
        if let Some(ready) = c.mcp_ready() {
            s.local(McpDiscovery, ready);
        }
        s.commands = c
            .available_commands()
            .map(|list| list.iter().map(|x| x.name.clone()).collect());
        if s.commands.is_some() {
            s.local(Commands, true);
            if s.get(Compact).implemented {
                s.advertised(Compact, c.has_compact_command());
            }
        }
        for (f, v) in [
            (Models, s.model.is_some()),
            (SelectModel, s.model.is_some()),
            (Thinking, s.thinking.is_some()),
            (SetThinking, s.thinking.is_some()),
            (Mode, s.mode.is_some()),
            (Config, !s.config.is_empty()),
            (Rewind, Controls::acp(c).rewind),
            (Forms, c.accepts_forms()),
            (Approval, c.has_reviewer()),
            (ToolDiffs, c.has_tool_diffs()),
            (Questions, c.accepts_questions()),
            (ResourceLink, true),
            (Mcp, true),
        ] {
            s.local(f, v);
        }
        if c.token_usage().is_some() {
            s.local(Tokens, true);
        }
        if c.context_usage().is_some() {
            s.local(Context, true);
        }
        if c.session_cost().is_some() {
            s.local(Cost, true);
        }
        s
    }
    pub(super) fn codex(c: &codex::Conversation) -> Self {
        let mut s = Self::new(Protocol::Codex, None);
        s.attached(c.is_attached());
        let config = c.settings();
        s.model = Some(c.model().into());
        s.thinking = config.effort.clone();
        // Native method availability is not negotiated by initialize. Do not
        // turn a list of implemented RPCs into a claim about this server version.
        if !config.experimental_queue {
            s.local(QueueList, false);
            s.local(QueueCancel, false);
        }
        s.local(Questions, config.has_questions());
        s.local(Forms, config.has_forms());
        s.local(Approval, config.has_reviewer());
        s.local(
            ToolDiffs,
            config.has_turn_details() || c.events.observer.is_some(),
        );
        if c.token_usage().is_some() {
            s.local(Tokens, true);
        }
        if c.catalog_unsupported() {
            s.local(Models, false);
            s.local(SelectModel, false);
            s.local(SetThinking, false);
        }
        if let Some(models) = c.cached_models() {
            s.model_choices = Some(models.iter().map(|m| m.model.clone()).collect());
            s.local(Models, true);
            // The unified selector requires a unique model and an advertised default.
            let mut counts = BTreeMap::new();
            for model in models {
                *counts.entry(&model.model).or_insert(0usize) += 1;
            }
            s.local(
                SelectModel,
                models.iter().any(|m| {
                    counts[&m.model] == 1
                        && m.default_effort
                            .as_ref()
                            .is_some_and(|e| m.efforts.contains(e))
                }),
            );
            let mut matching = models
                .iter()
                .filter(|m| m.id == c.model() || m.model == c.model());
            if let Some(m) = matching.next()
                && matching.next().is_none()
            {
                if let Some(v) = m.modalities.image {
                    s.advertised(Image, v);
                }
                if let Some(v) = m.modalities.audio {
                    s.advertised(Audio, v);
                }
                s.thinking_choices = Some(m.efforts.clone());
                s.local(SetThinking, !m.efforts.is_empty());
            }
        }
        if s.thinking.is_some() || s.thinking_choices.is_some() {
            s.local(Thinking, true);
        }
        s
    }
    pub(super) fn native(c: &native::Chat) -> Self {
        let mut s = Self::new(if c.pi { Protocol::Pi } else { Protocol::Claude }, None);
        s.attached(c.live());
        s.model = c.model.clone();
        s.model_choices = c.models.clone();
        s.thinking = c.thinking.clone();
        if let Some(commands) = &c.commands {
            s.commands = Some(commands.clone());
            s.local(Commands, true);
            if !c.pi {
                s.advertised(Compact, Controls::native(c).compact);
            }
        }
        if let Some(image) = c.image {
            s.advertised(Image, image);
        }
        if c.pi {
            s.local(Compact, true);
            s.local(Steer, true);
        }
        if let Some(models) = &c.models {
            s.local(Models, true);
            s.local(SelectModel, !models.is_empty());
        }
        s.local(Approval, c.tools.reviewer.is_some());
        s.local(FileCheckpoint, c.tools.checkpoints);
        if !c.pi {
            s.local(Mcp, !c.tools.claude_servers.is_empty());
            if let Some(ready) = c.mcp.ready {
                s.local(McpDiscovery, ready);
            }
        } else if c.tools.pi_agent_dir.is_none() {
            s.local(Mcp, false);
        }
        if !c.pi && c.events.has_tasks() {
            s.local(TaskActivity, true);
        }
        s.local(Resume, true);
        if !c.pi {
            s.local(Fork, true);
        }
        if c.usage.is_some() {
            s.local(Tokens, true);
        }
        if c.cost_usd.is_some() {
            s.local(Cost, true);
        }
        if s.thinking.is_some() {
            s.local(Thinking, true);
        }
        s
    }
}
fn selection(
    chat: &stdio::Conversation,
    category: Category,
) -> (Option<String>, Option<Vec<String>>) {
    let mut opts = chat
        .config_options()
        .iter()
        .filter(|o| o.category.as_ref() == Some(&category));
    let Some(opt) = opts.next() else {
        return (None, None);
    };
    let SessionConfigKind::Select(s) = &opt.kind else {
        return (None, None);
    };
    if opts.next().is_some() {
        return (None, None);
    }
    let choices = match &s.options {
        SessionConfigSelectOptions::Ungrouped(v) => v.iter().map(|o| o.value.to_string()).collect(),
        SessionConfigSelectOptions::Grouped(v) => v
            .iter()
            .flat_map(|g| &g.options)
            .map(|o| o.value.to_string())
            .collect(),
        #[allow(unreachable_patterns)]
        _ => return (None, None),
    };
    (Some(s.current_value.to_string()), Some(choices))
}
