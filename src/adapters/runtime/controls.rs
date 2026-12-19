use super::{Backend, Error, Session, stdio};
use stdio::{
    SessionConfigKind, SessionConfigOptionCategory as Category,
    SessionConfigSelectOptions as Options,
};

/// Local routes available for this session. Native servers can still reject operations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Controls {
    /// Branch at the current tip.
    pub fork: bool,
    /// Close the remote session.
    pub close: bool,
    /// Archive the remote session.
    pub archive: bool,
    /// Permanently delete the session.
    pub delete: bool,
    /// Explicit native compaction.
    pub compact: bool,
    /// In-turn steering via a dedicated channel.
    pub steer: bool,
    /// Rewind using a live ACP cursor or a persisted Codex turn.
    pub rewind: bool,
}

fn model_option(chat: &stdio::Conversation) -> Result<&stdio::SessionConfigOption, Error> {
    let mut opts = chat
        .config_options()
        .iter()
        .filter(|o| o.category == Some(Category::Model));
    let opt = opts.next().ok_or(Error::MethodNotFound)?;
    if opts.next().is_some() {
        return Err(Error::Configuration);
    }
    Ok(opt)
}

use crate::adapters::runtime::execution::Target;
impl Target<'_> {
    pub(in crate::adapters::runtime) fn require_mcp_tool(
        self,
        server: &str,
        tool: &str,
    ) -> Result<(), Error> {
        match self {
            Self::Acp(c) => c.require_mcp_tool(server, tool),
            Self::Codex(c) => c.require_mcp_tool(server, tool),
            Self::Native(c) => c.require_mcp_tool(server, tool),
        }
    }
    pub(in crate::adapters::runtime) fn monitor_mcp(
        self,
        server: &str,
    ) -> Result<stdio::McpMonitor, Error> {
        match self {
            Self::Acp(c) => c.monitor_mcp(server),
            Self::Codex(_) => Err(Error::MethodNotFound),
            Self::Native(c) if !c.pi => Err(Error::MethodNotFound),
            Self::Native(_) => Err(Error::UnsupportedMcp),
        }
    }
    pub(in crate::adapters::runtime) async fn ensure_mcp(self) -> Result<(), Error> {
        match self {
            Self::Acp(c) => c.ensure_mcp().await,
            Self::Codex(c) => c.ensure_mcp().await,
            Self::Native(c) => c.ensure_mcp().await,
        }
    }
    pub(in crate::adapters::runtime) async fn set_thinking(self, value: &str) -> Result<(), Error> {
        match self {
            Self::Acp(c) => {
                let mut opts = c
                    .config_options()
                    .iter()
                    .filter(|o| o.category == Some(Category::ThoughtLevel));
                let key = opts.next().ok_or(Error::MethodNotFound)?.id.to_string();
                if opts.next().is_some() {
                    return Err(Error::Configuration);
                }
                c.set_config_option(&key, value).await
            }
            Self::Codex(c) => {
                let model = c.model().to_owned();
                c.select_model(&model, value).await
            }
            Self::Native(c) => c.set_thinking(value).await,
        }
    }
    pub(in crate::adapters::runtime) async fn model_ids(self) -> Result<Vec<String>, Error> {
        match self {
            Self::Acp(c) => {
                let SessionConfigKind::Select(s) = &model_option(c)?.kind else {
                    return Err(Error::MethodNotFound);
                };
                match &s.options {
                    Options::Ungrouped(items) => {
                        Ok(items.iter().map(|o| o.value.to_string()).collect())
                    }
                    Options::Grouped(groups) => Ok(groups
                        .iter()
                        .flat_map(|g| &g.options)
                        .map(|o| o.value.to_string())
                        .collect()),
                    #[allow(unreachable_patterns)]
                    _ => Err(Error::MethodNotFound),
                }
            }
            Self::Codex(c) => Ok(c.models().await?.iter().map(|m| m.model.clone()).collect()),
            Self::Native(c) => c.model_ids().await,
        }
    }
    pub(in crate::adapters::runtime) async fn refresh_model_ids(
        self,
    ) -> Result<Vec<String>, Error> {
        match self {
            Self::Codex(c) => Ok(c
                .refresh_models()
                .await?
                .iter()
                .map(|m| m.model.clone())
                .collect()),
            Self::Native(c) => c.refresh_model_ids().await,
            Self::Acp(_) => Err(Error::MethodNotFound),
        }
    }
    pub(in crate::adapters::runtime) async fn select_model(self, id: &str) -> Result<(), Error> {
        if id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        match self {
            Self::Acp(c) => {
                let key = model_option(c)?.id.to_string();
                c.set_config_option(&key, id).await
            }
            Self::Codex(c) => {
                let effort = c
                    .models()
                    .await?
                    .iter()
                    .find(|m| m.model == id)
                    .and_then(|m| m.default_effort.clone())
                    .ok_or(Error::Configuration)?;
                c.select_model(id, &effort).await
            }
            Self::Native(c) => c.select(id).await,
        }
    }
    pub(in crate::adapters::runtime) async fn command_names(
        self,
    ) -> Result<Option<Vec<String>>, Error> {
        match self {
            Self::Acp(c) => Ok(c
                .available_commands()
                .map(|list| list.iter().map(|cmd| cmd.name.clone()).collect())),
            Self::Codex(_) => Err(Error::MethodNotFound),
            Self::Native(c) => c.command_names().await,
        }
    }
}
impl Session {
    /// Require this configured tool before each prompt. Does not grant permission.
    pub async fn require_mcp_tool(&mut self, server: &str, tool: &str) -> Result<(), Error> {
        self.with_target(async |t| t.require_mcp_tool(server, tool))
            .await
    }
    /// Bind discoveries from the actual ACP session's transport. Codex checks its own catalog.
    pub async fn monitor_mcp(&mut self, server: &str) -> Result<stdio::McpMonitor, Error> {
        self.with_target(async |t| t.monitor_mcp(server)).await
    }
    /// Check registered requirements without sending a prompt. No requirements means no probe.
    pub async fn ensure_mcp(&mut self) -> Result<(), Error> {
        self.with_target(async |t| t.ensure_mcp().await).await
    }
    async fn with_target<T>(
        &mut self,
        op: impl AsyncFnOnce(Target<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async move |chat| op(Target::Acp(chat)).await).await,
            Backend::Codex(c) => op(Target::Codex(c)).await,
            Backend::Native(c) => op(Target::Native(c)).await,
        }
    }
    /// Negotiated ACP lifecycle controls or direct CLI operations.
    pub fn controls(&self) -> Controls {
        match &self.0 {
            Backend::Acp(c) => Controls::acp(c.conversation()),
            Backend::Codex(_) => Controls::codex(),
            Backend::Native(c) => Controls::native(c),
        }
    }
    /// Use a native level or an advertised ACP thought-level ID. Claude accepts a numeric token budget.
    pub async fn set_thinking(&mut self, value: &str) -> Result<(), Error> {
        self.with_target(async |target| target.set_thinking(value).await)
            .await
    }
    /// Apply an advertised mode through the ACP config or legacy mode API.
    pub async fn set_mode(&mut self, mode: &str) -> Result<(), Error> {
        self.acp_mut()
            .ok_or(Error::MethodNotFound)?
            .run(async |chat| chat.set_mode(mode).await)
            .await
    }
    /// Apply an advertised ACP setting. Native protocol controls stay separate.
    pub async fn set_config_option(
        &mut self,
        id: &str,
        value: impl Into<stdio::SessionConfigOptionValue>,
    ) -> Result<(), Error> {
        let value = value.into();
        self.acp_mut()
            .ok_or(Error::MethodNotFound)?
            .run(async move |chat| chat.set_config_option(id, value).await)
            .await
    }
    /// Latest command names. ACP returns None until a snapshot arrives. Pi queries the CLI.
    pub async fn command_names(&mut self) -> Result<Option<Vec<String>>, Error> {
        self.with_target(async |target| target.command_names().await)
            .await
    }
    /// Wait up to acp_wait for the first ACP command snapshot without sending a prompt.
    /// A missing announcement returns None. An empty announcement returns Some(vec![]).
    /// Native backends use command_names with their usual control deadlines.
    pub async fn wait_for_command_names(
        &mut self,
        acp_wait: std::time::Duration,
    ) -> Result<Option<Vec<String>>, Error> {
        if let Backend::Acp(c) = &mut self.0 {
            match c
                .run(async |chat| chat.wait_for_commands(acp_wait).await.map(|_| ()))
                .await
            {
                Err(Error::TimedOut) => return Ok(None),
                result => result?,
            }
        }
        self.command_names().await
    }
    /// Model reported by the CLI or explicitly selected for the next turn.
    pub fn model(&self) -> Option<&str> {
        match &self.0 {
            Backend::Acp(c) => match &model_option(c.conversation()).ok()?.kind {
                SessionConfigKind::Select(s) => Some(s.current_value.0.as_ref()),
                _ => None,
            },
            Backend::Codex(c) => Some(c.model()),
            Backend::Native(c) => c.model.as_deref(),
        }
    }
    /// Advertised model identifiers. Pi IDs use provider/model.
    pub async fn model_ids(&mut self) -> Result<Vec<String>, Error> {
        self.with_target(async |target| target.model_ids().await)
            .await
    }
    /// Force a Codex or Pi catalog query. ACP uses pushed settings and Claude
    /// supplies an initialization snapshot, so neither exposes this RPC.
    pub async fn refresh_model_ids(&mut self) -> Result<Vec<String>, Error> {
        self.with_target(async |target| target.refresh_model_ids().await)
            .await
    }
    /// Select an advertised model. Codex uses its advertised default effort.
    pub async fn select_model(&mut self, id: &str) -> Result<(), Error> {
        self.with_target(async |target| target.select_model(id).await)
            .await
    }
    /// Read a Codex turn's saved status in this session. None is inconclusive.
    pub async fn saved_turn(
        &mut self,
        turn_id: &str,
    ) -> Result<Option<crate::adapters::codex::TurnSummary>, Error> {
        self.codex_mut()
            .ok_or(Error::MethodNotFound)?
            .saved_turn(turn_id)
            .await
    }
    /// Preview the Codex turn ID for removing the latest count turns without modifying history.
    pub async fn rewind_target(&mut self, count: u32) -> Result<String, Error> {
        match &mut self.0 {
            Backend::Codex(c) => c.rewind_target(count).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Rewind to an ACP cursor or to just before a Codex turn. Does not undo external actions.
    pub async fn rewind(&mut self, id: &str) -> Result<(), Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.rewind(id).await).await,
            Backend::Codex(c) => c.revert_before(id).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Fork at a live ACP cursor or through a Codex turn, inclusive.
    pub async fn fork_at(&mut self, id: &str) -> Result<String, Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.fork_at(id).await).await,
            Backend::Codex(c) => c.fork(Some(id)).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Exclude the specified Codex turn and everything after it from the new branch.
    pub async fn fork_before(&mut self, turn_id: &str) -> Result<String, Error> {
        match &mut self.0 {
            Backend::Codex(c) => c.fork_before(turn_id).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Create a branch, leaving this session at the original tip.
    pub async fn fork(&mut self) -> Result<String, Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.fork().await).await,
            Backend::Codex(c) => c.fork(None).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Ask Pi or a Claude session advertising /compact to prioritize specific details.
    /// Observe the Pi summary or Claude compaction boundaries via on_update.
    pub async fn compact_with_instructions(&mut self, instructions: &str) -> Result<(), Error> {
        match &mut self.0 {
            Backend::Native(c) => c.compact(Some(instructions)).await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Request compaction. Codex returns the confirmed turn ID. An advertised /compact
    /// command ending normally confirms the command turn, not how much history was saved.
    pub async fn compact(&mut self) -> Result<Option<String>, Error> {
        if !self.controls().compact {
            return Err(Error::MethodNotFound);
        }
        match &mut self.0 {
            Backend::Codex(c) => c.compact().await.map(Some),
            Backend::Acp(c) => {
                let reason = c
                    .run(async |chat| chat.prompt("/compact", |_| {}).await)
                    .await?;
                if reason != super::StopReason::EndTurn {
                    return Err(Error::TurnFailed);
                }
                Ok(None)
            }
            Backend::Native(c) => c.compact(None).await.map(|()| None),
        }
    }
    /// Close the remote session without deleting it.
    pub async fn close(&mut self) -> Result<(), Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.close().await).await,
            Backend::Codex(c) => c.close().await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Archive the current session.
    pub async fn archive(&mut self) -> Result<(), Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.archive().await).await,
            Backend::Codex(c) => c.archive().await,
            _ => Err(Error::MethodNotFound),
        }
    }
    /// Permanently delete the current session. Requires explicit host authorization.
    pub async fn delete(&mut self) -> Result<(), Error> {
        match &mut self.0 {
            Backend::Acp(c) => c.run(async |chat| chat.delete().await).await,
            Backend::Codex(c) => c.delete().await,
            _ => Err(Error::MethodNotFound),
        }
    }
}

impl Controls {
    pub(crate) fn acp(c: &stdio::Conversation) -> Self {
        let caps = c.session_capabilities();
        Self {
            compact: c.has_compact_command(),
            rewind: c.cursors().values().any(|c| c.rewind),
            fork: caps.fork.is_some(),
            close: caps.close.is_some(),
            archive: caps.archive.is_some(),
            delete: caps.delete.is_some(),
            ..Default::default()
        }
    }
    pub(crate) fn codex() -> Self {
        Self {
            fork: true,
            close: true,
            archive: true,
            delete: true,
            compact: true,
            steer: true,
            rewind: true,
        }
    }
    pub(in crate::adapters::runtime) fn native(c: &super::native::Chat) -> Self {
        Self {
            compact: c.can_compact(),
            steer: c.pi,
            ..Default::default()
        }
    }
}
