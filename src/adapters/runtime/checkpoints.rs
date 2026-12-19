//! Claude file restoration is independent of conversation rewind.
use super::{Backend, Error, Session};
use serde::Deserialize;
use serde_json::json;

/// A confirmed user message in one Claude session. The CLI may not have retained a snapshot.
#[derive(Clone)]
pub struct FileCheckpoint {
    session_id: String,
    message_id: String,
}

impl FileCheckpoint {
    /// User message UUID, not an ACP cursor.
    pub fn message_id(&self) -> &str {
        &self.message_id
    }
}

/// Result from Claude's file checkpoint service. Missing counts are unknown.
/// Paths are sensitive CLI output and must not be used as authorized filesystem paths.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[must_use = "check can_rewind and skipped_links before reporting success"]
pub struct FileRewindResult {
    /// False when the CLI cannot restore this checkpoint.
    pub can_rewind: bool,
    /// Files the preview expects to change.
    pub files_changed: Option<Vec<String>>,
    /// Lines added by restoring.
    pub insertions: Option<u64>,
    /// Lines removed by restoring.
    pub deletions: Option<u64>,
    /// Paths skipped by Claude's filesystem safety checks.
    pub skipped_links: Option<u64>,
}

impl Session {
    /// Capture the last confirmed Claude user message before sending the next prompt.
    /// Requires NativeTools::with_claude_file_checkpointing.
    pub fn file_checkpoint(&self) -> Option<FileCheckpoint> {
        let Backend::Native(chat) = &self.0 else {
            return None;
        };
        Some(FileCheckpoint {
            session_id: chat.opened.id.clone(),
            message_id: chat.checkpoint.clone()?,
        })
    }

    /// Ask the CLI for a dry run. No files are restored.
    pub async fn preview_file_rewind(
        &mut self,
        checkpoint: &FileCheckpoint,
    ) -> Result<FileRewindResult, Error> {
        self.file_rewind(checkpoint, true).await
    }

    /// Restore tracked files to this message's checkpoint. May overwrite or delete files.
    /// Obtain explicit host authorization first. History stays intact. Never retry blindly.
    pub async fn rewind_files(
        &mut self,
        checkpoint: &FileCheckpoint,
    ) -> Result<FileRewindResult, Error> {
        self.file_rewind(checkpoint, false).await
    }

    async fn file_rewind(
        &mut self,
        checkpoint: &FileCheckpoint,
        dry_run: bool,
    ) -> Result<FileRewindResult, Error> {
        let Backend::Native(chat) = &mut self.0 else {
            return Err(Error::MethodNotFound);
        };
        if chat.pi || !chat.tools.checkpoints {
            return Err(Error::MethodNotFound);
        }
        if checkpoint.session_id != chat.opened.id {
            return Err(Error::SessionMismatch);
        }
        let data = chat
            .control(
                "rewind_files",
                json!({
                    "user_message_id":checkpoint.message_id, "dry_run":dry_run,
                }),
            )
            .await?;
        serde_json::from_value(data).map_err(|_| Error::InvalidResponse)
    }
}
