//! Explicit built-in tool access for direct CLI protocols.
use crate::Error;
use serde_json::Value;
use std::{collections::HashSet, pin::Pin};

/// One Claude Code request for a single tool invocation. Inputs are private and untrusted.
pub struct ClaudeApproval {
    /// Verified active session.
    pub session_id: String,
    /// CLI control request ID.
    pub request_id: String,
    /// Exact name from the configured tool list.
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
    /// Enable Claude Code's file checkpoint storage in the child process.
    /// This does not grant tools or automatically restore any file.
    pub fn with_claude_file_checkpointing(mut self) -> Self {
        self.checkpoints = true;
        self
    }
    /// Handle Claude's can_use_tool requests. An absent reviewer denies incoming requests.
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
