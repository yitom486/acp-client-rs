//! Explicit built-in tool access for direct CLI protocols.
use crate::{Error, adapters::mcp::McpServer};
use serde_json::Value;
use std::{collections::HashSet, pin::Pin};

/// One Claude Code request for a single tool invocation. Inputs are private and untrusted.
pub struct ClaudeApproval {
    /// Verified active session.
    pub session_id: String,
    /// CLI control request ID.
    pub request_id: String,
    /// Exact built-in name or qualified mcp__SERVER__TOOL from a configured server.
    pub tool: String,
    /// Input to be permitted or declined without modification.
    pub input: Value,
}
type Review =
    Box<dyn Fn(ClaudeApproval) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// Opt into specific built-ins. Enabling a tool delegates its execution to the CLI.
/// Local CLI policies may permit a tool without requesting approval from this client.
#[derive(Default)]
pub struct NativeTools {
    pub(super) names: String,
    pub(super) reviewer: Option<Review>,
    pub(super) checkpoints: bool,
    pub(super) claude_servers: Vec<McpServer>,
    pub(super) pi_agent_dir: Option<String>,
}
impl NativeTools {
    /// Only exact tool identifiers. No wildcards, CLI flags or special tool sets.
    pub fn new(names: &[&str]) -> Result<Self, Error> {
        let mut seen = HashSet::new();
        for name in names {
            if name.is_empty()
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || matches!(
                    name.to_ascii_lowercase().as_str(),
                    "default" | "all" | "none"
                )
                || !seen.insert(*name)
            {
                return Err(Error::Configuration);
            }
        }
        Ok(Self {
            names: names.join(","),
            ..Self::default()
        })
    }
    /// Attach trusted servers to this Claude process via stream-json, never argv.
    /// Group callers supply servers in the session request instead.
    pub fn with_claude_mcp_servers(mut self, servers: Vec<McpServer>) -> Result<Self, Error> {
        super::claude_mcp::validate(&servers)?;
        self.claude_servers = servers;
        Ok(self)
    }

    /// Load Pi's built-in MCP extension from an explicitly trusted Pi profile.
    /// This selects the entire profile (including auth and sessions). Pi may also
    /// connect trusted project servers. Tool selection is not an authorization boundary.
    pub fn with_pi_mcp(
        mut self,
        agent_dir: &std::path::Path,
        tools: &[&str],
    ) -> Result<Self, Error> {
        if !agent_dir.is_absolute() || tools.is_empty() || self.pi_agent_dir.is_some() {
            return Err(Error::Configuration);
        }
        let mut seen = HashSet::new();
        for &name in tools {
            let (server, tool) = name
                .strip_prefix("mcp__")
                .and_then(|s| s.split_once("__"))
                .ok_or(Error::InvalidMcp)?;
            if server.is_empty()
                || tool.is_empty()
                || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                || !seen.insert(name)
                || self.names.split(',').any(|n| n == name)
            {
                return Err(Error::InvalidMcp);
            }
        }
        if !self.names.is_empty() {
            self.names.push(',');
        }
        self.names.push_str(&tools.join(","));
        self.pi_agent_dir = Some(agent_dir.to_str().ok_or(Error::Configuration)?.to_owned());
        Ok(self)
    }

    /// Enable Claude Code's file checkpoint storage in the child process.
    /// This does not grant tools or automatically restore any file.
    pub fn with_claude_file_checkpointing(mut self) -> Self {
        self.checkpoints = true;
        self
    }
    /// Handle Claude's can_use_tool requests, including configured MCP servers.
    /// Match the complete name and input. An absent reviewer denies incoming requests.
    /// Pi has no equivalent per-tool hook here and rejects this setting.
    pub fn with_claude_reviewer<F>(
        mut self,
        reviewer: impl Fn(ClaudeApproval) -> F + Send + Sync + 'static,
    ) -> Self
    where
        F: Future<Output = bool> + Send + 'static,
    {
        self.reviewer = Some(Box::new(move |approval| Box::pin(reviewer(approval))));
        self
    }
}
