//! Workspace-scoped discovery and experimental pending submissions.
use super::{Conversation, string};
use crate::Error;
use serde_json::json;
use std::path::Path;

/// Native skill metadata. Treat all text and paths as untrusted.
pub struct Skill {
    /// Name reported by the server.
    pub name: String,
    /// Display description, never instructions.
    pub description: String,
    /// Source scope, including future server values.
    pub scope: String,
    /// Discovery is not authorization to execute.
    pub enabled: bool,
}
/// One workspace's discovery response.
pub struct SkillCatalog {
    /// Includes disabled skills.
    pub skills: Vec<Skill>,
    /// Entries the server could not load, excluding private diagnostics.
    pub error_count: usize,
}
/// Pending submission metadata. No prompt, attachments or credentials.
pub struct QueuedSubmission {
    /// Server identifier used for removal.
    pub id: String,
    /// Client-provided user message identifier.
    pub client_message_id: String,
}
/// One native page, not a durable snapshot.
pub struct QueuePage {
    /// Submissions pending at read time.
    pub entries: Vec<QueuedSubmission>,
    /// Continue only on this thread.
    pub next_cursor: Option<String>,
}
impl Conversation {
    /// Query only this workspace. This does not install or activate a skill.
    pub async fn skills(&mut self, force_reload: bool) -> Result<SkillCatalog, Error> {
        let reply = self
            .read_rpc(
                "skills/list",
                json!({"cwds":[self.cwd],"forceReload":force_reload}),
            )
            .await?;
        let [entry] = reply["data"]
            .as_array()
            .ok_or(Error::InvalidResponse)?
            .as_slice()
        else {
            return Err(Error::InvalidResponse);
        };
        if !super::same_workspace(Path::new(string(&entry["cwd"])?), &self.cwd) {
            return Err(Error::SessionMismatch);
        }
        let skills = entry["skills"]
            .as_array()
            .ok_or(Error::InvalidResponse)?
            .iter()
            .map(|s| {
                Ok(Skill {
                    name: string(&s["name"])?.into(),
                    description: s["description"]
                        .as_str()
                        .ok_or(Error::InvalidResponse)?
                        .into(),
                    scope: string(&s["scope"])?.into(),
                    enabled: s["enabled"].as_bool().ok_or(Error::InvalidResponse)?,
                })
            })
            .collect::<Result<_, Error>>()?;
        Ok(SkillCatalog {
            skills,
            error_count: entry["errors"]
                .as_array()
                .ok_or(Error::InvalidResponse)?
                .len(),
        })
    }

    /// Read the actual pending queue. Opt in with Config::experimental_queue.
    pub async fn queue_page(
        &mut self,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<QueuePage, Error> {
        if !self.config.experimental_queue {
            return Err(Error::MethodNotFound);
        }
        if limit == 0 || cursor.is_some_and(|c| c.trim().is_empty()) {
            return Err(Error::Configuration);
        }
        let response = self
            .read_rpc(
                "thread/queue/list",
                json!({"threadId":self.opened.id,"limit":limit,"cursor":cursor}),
            )
            .await?;
        if response
            .get("threadId")
            .is_some_and(|id| *id != self.opened.id)
        {
            return Err(Error::SessionMismatch);
        }
        let entries = response["data"]
            .as_array()
            .ok_or(Error::InvalidResponse)?
            .iter()
            .map(|x| {
                Ok(QueuedSubmission {
                    id: string(&x["id"])?.into(),
                    client_message_id: string(&x["clientUserMessageId"])?.into(),
                })
            })
            .collect::<Result<_, Error>>()?;
        let next_cursor = response
            .get("nextCursor")
            .filter(|v| !v.is_null())
            .map(string)
            .transpose()?
            .map(str::to_owned);
        if next_cursor.is_some() && next_cursor.as_deref() == cursor {
            return Err(Error::InvalidResponse);
        }
        Ok(QueuePage {
            entries,
            next_cursor,
        })
    }

    /// Remove a still-pending submission, never interrupt a running turn.
    /// False does not prove completion. Reconcile ambiguous errors before retrying.
    pub async fn cancel_queued(&mut self, id: &str) -> Result<bool, Error> {
        if !self.config.experimental_queue {
            return Err(Error::MethodNotFound);
        }
        if id.trim().is_empty() {
            return Err(Error::Configuration);
        }
        self.read_rpc(
            "thread/queue/delete",
            json!({"threadId":self.opened.id,"queuedSubmissionId":id}),
        )
        .await?["deleted"]
            .as_bool()
            .ok_or(Error::InvalidResponse)
    }
}
