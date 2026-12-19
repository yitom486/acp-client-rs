use super::string;
use crate::Error;
use serde_json::Value;

/// Public tool metadata. Raw commands, arguments, results and patches are omitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolInfo {
    /// Native item type, such as mcpToolCall or fileChange.
    pub kind: String,
    /// MCP server, when supplied.
    pub server: Option<String>,
    /// Structured tool name, when supplied.
    pub tool: Option<String>,
    /// Native execution status, when supplied.
    pub status: Option<String>,
}

impl ToolInfo {
    pub(super) fn acp_kind(&self) -> Option<crate::adapters::events::ToolKind> {
        use crate::adapters::events::ToolKind;
        match self.kind.as_str() {
            "commandExecution" => Some(ToolKind::Execute),
            "fileChange" => Some(ToolKind::Edit),
            "webSearch" => Some(ToolKind::Search),
            "imageView" => Some(ToolKind::Read),
            _ => None,
        }
    }
    pub(super) fn parse(item: &Value) -> Option<Self> {
        let kind = item["type"].as_str()?;
        if !matches!(
            kind,
            "mcpToolCall"
                | "commandExecution"
                | "fileChange"
                | "dynamicToolCall"
                | "collabAgentToolCall"
                | "webSearch"
                | "imageView"
                | "imageGeneration"
                | "sleep"
        ) {
            return None;
        }
        let field = |key: &str| item[key].as_str().map(str::to_owned);
        Some(Self {
            kind: kind.into(),
            server: field("server"),
            tool: field("tool"),
            status: field("status"),
        })
    }
}

/// Changes in native tool execution. Treat progress and output as sensitive.
pub enum ToolActivity {
    /// Tool execution began.
    Started(ToolInfo),
    /// MCP server progress message.
    Progress(String),
    /// Command or file operation output chunk.
    Output(String),
    /// Number of file changes in the updated patch.
    PatchUpdated(usize),
    /// Final snapshot, including failed calls.
    Completed(ToolInfo),
}

/// A tool event scoped to the current thread and turn.
pub struct ToolEvent {
    /// Native thread identifier.
    pub thread_id: String,
    /// Native turn identifier.
    pub turn_id: String,
    /// Correlates start, updates and completion.
    pub item_id: String,
    /// Activity that triggered this event.
    pub activity: ToolActivity,
}

impl ToolEvent {
    pub(super) fn status(&self) -> Option<crate::adapters::events::ToolCallStatus> {
        use crate::adapters::events::ToolCallStatus;
        let info = match &self.activity {
            ToolActivity::Started(info) | ToolActivity::Completed(info) => info,
            _ => return None,
        };
        match info.status.as_deref()? {
            "inProgress" => Some(ToolCallStatus::InProgress),
            "completed" => Some(ToolCallStatus::Completed),
            "failed" => Some(ToolCallStatus::Failed),
            "pending" => Some(ToolCallStatus::Pending),
            _ => None,
        }
    }

    pub(super) fn parse(method: &str, p: &Value) -> Result<Option<Self>, Error> {
        let text = |key: &str| {
            p[key]
                .as_str()
                .map(str::to_owned)
                .ok_or(Error::InvalidResponse)
        };
        let mut id = &p["itemId"];
        let activity = match method {
            "item/started" | "item/completed" => {
                let Some(info) = ToolInfo::parse(&p["item"]) else {
                    return Ok(None);
                };
                id = &p["item"]["id"];
                if method == "item/started" {
                    ToolActivity::Started(info)
                } else {
                    ToolActivity::Completed(info)
                }
            }
            "item/mcpToolCall/progress" => ToolActivity::Progress(text("message")?),
            "item/commandExecution/outputDelta" | "item/fileChange/outputDelta" => {
                ToolActivity::Output(text("delta")?)
            }
            "item/fileChange/patchUpdated" => ToolActivity::PatchUpdated(
                p["changes"].as_array().ok_or(Error::InvalidResponse)?.len(),
            ),
            _ => return Ok(None),
        };
        Ok(Some(Self {
            thread_id: text("threadId")?,
            turn_id: text("turnId")?,
            item_id: string(id)?.to_owned(),
            activity,
        }))
    }
}

// Only spawn establishes parentage. A wait/send may target an unrelated peer.
// Never forward the collab prompt, agent message, or raw state object.
pub(super) fn observe_children(
    parent: &str,
    method: &str,
    item: &Value,
    events: &crate::adapters::events::Events,
) {
    if !matches!(method, "item/started" | "item/completed")
        || item["type"] != "collabAgentToolCall"
        || item["senderThreadId"] != parent
    {
        return;
    }
    let Some(receivers) = item["receiverThreadIds"]
        .as_array()
        .filter(|ids| ids.len() <= 256)
    else {
        return;
    };
    let spawn = item["tool"] == "spawnAgent"
        && item["status"] != "failed"
        && item["status"] != "interrupted";
    let mut seen = std::collections::HashSet::new();
    for id in receivers.iter().filter_map(Value::as_str) {
        if id == parent || !seen.insert(id) {
            continue;
        }
        let status = match item["agentsStates"][id]["status"].as_str() {
            Some("pendingInit" | "running") => "working",
            Some("interrupted" | "shutdown") => "stopped",
            Some("completed") => "completed",
            Some("errored" | "notFound") => "failed",
            None if spawn => "working",
            _ => continue,
        };
        events.child(id, Some(status), spawn);
    }
}

/// Opt-in, sensitive native detail. Never broadcast or mixed into assistant text.
pub struct TurnDetail<'a> {
    /// Matched active thread.
    pub thread_id: &'a str,
    /// Matched active turn.
    pub turn_id: &'a str,
    /// Public summary deltas, file changes, aggregate patches or interaction identifiers.
    pub detail: Detail<'a>,
}

/// Private native patch for one item, with no raw commands or tool output.
pub struct FileChange<'a> {
    /// Untrusted path supplied by the CLI.
    pub path: &'a str,
    /// Native operation.
    pub kind: PatchKind<'a>,
    /// Native patch text, not an ACP old/new text pair.
    pub diff: &'a str,
}

/// Operation supplied by Codex for a file change.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PatchKind<'a> {
    /// New file.
    Add,
    /// File removal.
    Delete,
    /// File edit, optionally including a move.
    Update {
        /// Destination supplied by the server.
        move_path: Option<&'a str>,
    },
}

impl<'a> FileChange<'a> {
    fn parse(value: &'a Value) -> Option<Self> {
        let kind = &value["kind"];
        let kind = match kind["type"].as_str()? {
            "add" => PatchKind::Add,
            "delete" => PatchKind::Delete,
            "update" => PatchKind::Update {
                move_path: match &kind["move_path"] {
                    Value::Null => None,
                    path => Some(string(path).ok()?),
                },
            },
            _ => return None,
        };
        Some(Self {
            path: string(&value["path"]).ok()?,
            kind,
            diff: value["diff"].as_str()?,
        })
    }
}

/// Native data without a lossless general ACP mapping.
#[non_exhaustive]
pub enum Detail<'a> {
    /// Current file list for one item. Replace the previous list for this ID.
    FileChanges {
        /// Native fileChange item, scoped to this thread and turn.
        item_id: &'a str,
        /// Ordered, possibly empty changes. Delivery does not prove application.
        changes: Vec<FileChange<'a>>,
    },
    /// Replacement snapshot of the whole turn's unified diff, not a delta.
    Diff {
        /// May contain private file content.
        diff: &'a str,
    },
    /// Public reasoning summary only.
    Summary {
        /// Reasoning item.
        item_id: &'a str,
        /// Zero-based summary part.
        index: u64,
        /// Incremental public text.
        delta: &'a str,
    },
    /// A scoped server request. Observing it cannot grant permission.
    Interaction {
        /// Native RPC method.
        method: &'a str,
        /// Original JSON-RPC ID.
        request_id: &'a Value,
    },
}

impl super::Config {
    /// Observe matched live detail synchronously. Do not log patches or block the reader.
    pub fn with_turn_details(
        mut self,
        send: impl Fn(TurnDetail<'_>) + Send + Sync + 'static,
    ) -> Self {
        self.details = Some(Box::new(send));
        self
    }
    pub(super) fn detail(
        &self,
        events: &crate::adapters::events::Events,
        thread_id: &str,
        turn_id: &str,
        method: &str,
        msg: &Value,
    ) {
        if self.details.is_none() && !events.has_native_observer() {
            return;
        }
        let p = &msg["params"];
        let detail = if let Some(request_id) = msg.get("id") {
            Detail::Interaction { method, request_id }
        } else {
            match method {
                "item/fileChange/patchUpdated" | "item/started" | "item/completed" => {
                    let (id, changes) = if method == "item/fileChange/patchUpdated" {
                        (&p["itemId"], &p["changes"])
                    } else if p["item"]["type"] == "fileChange" {
                        (&p["item"]["id"], &p["item"]["changes"])
                    } else {
                        return;
                    };
                    let (Ok(item_id), Some(list)) = (string(id), changes.as_array()) else {
                        return;
                    };
                    // A partial list could be mistaken for the entire replacement.
                    let Some(changes) = list
                        .iter()
                        .map(FileChange::parse)
                        .collect::<Option<Vec<_>>>()
                    else {
                        return;
                    };
                    Detail::FileChanges { item_id, changes }
                }
                "turn/diff/updated" => {
                    let Some(diff) = p["diff"].as_str() else {
                        return;
                    };
                    Detail::Diff { diff }
                }
                "item/reasoning/summaryTextDelta" => {
                    let (Some(item_id), Some(index), Some(delta)) = (
                        p["itemId"].as_str(),
                        p["summaryIndex"].as_u64(),
                        p["delta"].as_str(),
                    ) else {
                        return;
                    };
                    Detail::Summary {
                        item_id,
                        index,
                        delta,
                    }
                }
                _ => return,
            }
        };
        let detail = TurnDetail {
            thread_id,
            turn_id,
            detail,
        };
        #[cfg(feature = "runtimes")]
        if let Some(sink) = &events.observer {
            sink.emit(
                Some(turn_id),
                crate::adapters::runtime::NativePayload::CodexDetail(&detail),
            );
        }
        if let Some(send) = &self.details {
            send(detail);
        }
    }
}
