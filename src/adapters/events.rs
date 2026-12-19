//! Bounded, per-conversation observation. No task or background reader is started.
#[cfg(feature = "runtimes")]
use super::runtime::{NativePayload, NativeSink, NativeTool, ToolPayload};
use agent_client_protocol::v1::schema::{
    SessionNotification, SessionUpdate, ToolCall, ToolCallUpdate, ToolCallUpdateFields,
};
pub use agent_client_protocol::v1::schema::{ToolCallStatus, ToolKind};
use std::sync::Arc;
use tokio::sync::broadcast;

/// Provider status signals, separate from assistant output and credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A provider is retrying internally. The host must not resubmit the turn.
    Retry,
    /// A usage or billing limit was reported.
    Quota,
    /// The peer started compacting the context.
    Compacting,
    /// Context compaction finished.
    Compacted,
    /// The peer reported a failed compaction.
    CompactionFailed,
    /// The peer reported an authentication issue.
    Authentication,
}

/// Live metadata only. Existing callbacks remain the source of text and detailed tool events.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SessionEvent {
    /// Latest Claude task metadata, scoped to this session. Not a session handle.
    #[cfg(feature = "runtimes")]
    Task(TaskActivity),
    /// Child session activity scoped to its parent, without nested content.
    Child {
        /// Child session ID.
        id: String,
        /// Normalized lifecycle status, or None for an update to the child transcript.
        status: Option<String>,
    },
    /// Non-text status reported by an agent.
    Notice(Notice),
    /// Exit code from a typed tool result. Output is never broadcast.
    ShellExit {
        /// Correlation ID within this session.
        id: String,
        /// Exit code, including non-zero failures.
        code: i32,
    },
    /// Bytes delivered to the assistant text callback.
    Output {
        /// Size of this UTF-8 chunk.
        bytes: usize,
    },
    /// Tool activity, without arguments, command lines or results.
    Tool {
        /// Provider item ID for correlation within this session.
        id: String,
        /// A known status, or None for progress without a status change.
        status: Option<ToolCallStatus>,
    },
    /// Latest context occupancy when the provider reports both values.
    Context {
        /// Tokens currently used.
        used: u64,
        /// Context window size in tokens.
        capacity: u64,
    },
    /// Codex token counters changed. Read token_usage separately, not as context occupancy.
    TokenUsageChanged,
    /// Native skill metadata is stale. Query the authorized workspace again.
    SkillsChanged,
    /// The Codex or Pi model catalog changed or was invalidated. Re-read capabilities.
    ModelsChanged,
    /// The agent replaced its slash-command catalog.
    CommandsChanged {
        /// Number of commands in the new snapshot.
        count: usize,
    },
    /// Standard ACP replaced its current configuration options.
    ConfigChanged,
    /// A previously accepted URL request completed. This is not an authorization grant.
    ElicitationComplete {
        /// The original connection-local elicitation identifier.
        id: String,
    },
    /// Account metadata changed. Read the snapshot separately.
    AccountChanged,
    /// Quota changed. ACP replaces the full snapshot. Codex may send sparse updates.
    RateLimitsChanged,
}

/// One receiver per subscriber. A lagging subscriber gets RecvError::Lagged.
/// Dropping the receiver unsubscribes it without affecting the session.
pub type Subscription = broadcast::Receiver<SessionEvent>;

/// Latest observed activity of a child under this parent. It conveys no permission
/// to control or resume the child. Only the 256 most recently active IDs are retained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildSession {
    /// Agent-provided ID, meaningful within this parent.
    pub id: String,
    /// Last reported lifecycle state. Activity alone does not replace it.
    pub status: Option<String>,
    /// Number of activity updates without lifecycle information.
    pub updates: u64,
}

/// Most recent status of a Claude task. Task IDs are not resumable session IDs.
/// Prompt text, descriptions, paths, summaries and tool payloads are excluded.
#[cfg(feature = "runtimes")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskActivity {
    /// Native task ID, unique only in this session.
    pub task_id: String,
    /// Native run ID if the CLI distinguishes repeated runs of this task.
    pub run_id: Option<String>,
    /// Tool use that started this task, when reported.
    pub tool_use_id: Option<String>,
    /// Parent task within this session, when supplied.
    pub parent_task_id: Option<String>,
    /// Native task category, for example local_agent or local_bash.
    pub task_type: Option<String>,
    /// Last explicit status. A start or progress notification alone sets no status.
    pub status: Option<String>,
    /// Latest reported background flag, independent of completion.
    pub background: Option<bool>,
    /// Number of progress notifications seen for this run.
    pub progress: u64,
}

#[derive(Default)]
struct Activity {
    children: Vec<ChildSession>,
    #[cfg(feature = "runtimes")]
    tasks: Vec<TaskActivity>,
}

/// Evidence for the initial prompt only. Setup RPCs are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// No attempt to submit the prompt.
    NotSent,
    /// A write was started. Partial delivery cannot be excluded.
    Attempted,
    /// The ACP SDK accepted a submission. Pipe flush is not observable.
    Submitted,
    /// Native transport completed its write.
    Written,
}

/// Engine outcome, independent of whether a local deadline expired.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Outcome {
    /// Still live.
    Pending,
    /// Ended before prompt submission.
    NotSent,
    /// Received normal completion, including non-default stop reasons.
    Completed,
    /// Received a correlated refusal of the initial prompt.
    Rejected,
    /// Explicit terminal failure.
    Failed,
    /// Confirmed interruption. Effects may already have occurred.
    Cancelled,
    /// No conclusive acknowledgement of interruption.
    CancelUnconfirmed,
    /// A write was possible and no definitive result is available.
    Unknown,
}

/// Monotonic evidence for one request. IDs are scoped to their connection.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Execution {
    /// Session selected by the caller.
    pub session_id: agent_client_protocol::v1::schema::SessionId,
    /// Native wire request ID, not an idempotency key.
    pub request_id: Option<String>,
    /// Server-assigned turn ID, if available.
    pub turn_id: Option<String>,
    /// Most recent public message or item ID, when supplied.
    pub message_id: Option<String>,
    /// Initial prompt transport evidence.
    pub delivery: Delivery,
    /// Positive native start acknowledgement.
    pub accepted: bool,
    /// Explicit queue evidence, without promising a subsequent receipt.
    pub queued: bool,
    /// Execution or content activity observed.
    pub running: bool,
    /// Terminal evidence. Never retry on the basis of an error code alone.
    pub outcome: Outcome,
}

#[derive(Clone)]
pub(super) struct Events {
    broadcast: broadcast::Sender<SessionEvent>,
    updates: Option<UpdateSink>,
    activity: Arc<std::sync::Mutex<Activity>>,
    pub(super) progress: Option<std::sync::Weak<tokio::sync::watch::Sender<Execution>>>,
    #[cfg(feature = "runtimes")]
    pub(super) observer: Option<NativeSink>,
}
#[derive(Clone)]
struct UpdateSink {
    session: String,
    send: Arc<dyn Fn(SessionNotification) + Send + Sync>,
}
impl Default for Events {
    fn default() -> Self {
        Self {
            broadcast: broadcast::channel(64).0,
            updates: None,
            activity: Default::default(),
            progress: None,
            #[cfg(feature = "runtimes")]
            observer: None,
        }
    }
}
impl Events {
    pub fn record(&self, f: impl FnOnce(&mut Execution)) {
        if let Some(tx) = self.progress.as_ref().and_then(std::sync::Weak::upgrade) {
            tx.send_modify(f);
        }
    }

    #[cfg(feature = "stdio")]
    pub fn compaction(
        &self,
        id: &str,
        status: agent_client_protocol::v1::schema::CompactionStatus,
        summary: Option<&str>,
    ) {
        use agent_client_protocol::v1::schema::{CompactionStatus, CompactionUpdate};
        self.update(|| {
            let mut update = CompactionUpdate::new(id.to_owned(), status.clone());
            if let Some(text) = summary {
                update = update.summary(vec![text.to_owned().into()]);
            }
            SessionUpdate::CompactionUpdate(update)
        });
        self.publish(SessionEvent::Notice(match status {
            CompactionStatus::InProgress => Notice::Compacting,
            CompactionStatus::Completed => Notice::Compacted,
            _ => Notice::CompactionFailed,
        }));
    }

    pub fn children(&self) -> Vec<ChildSession> {
        self.activity.lock().unwrap().children.clone()
    }
    #[cfg(feature = "runtimes")]
    pub fn has_tasks(&self) -> bool {
        !self.activity.lock().unwrap().tasks.is_empty()
    }
    #[cfg(feature = "runtimes")]
    pub fn tasks(&self) -> Vec<TaskActivity> {
        self.activity.lock().unwrap().tasks.clone()
    }
    #[cfg(feature = "runtimes")]
    pub fn task(&self, mut task: TaskActivity) {
        let mut activity = self.activity.lock().unwrap();
        let tasks = &mut activity.tasks;
        if let Some(index) = tasks.iter().position(|t| t.task_id == task.task_id) {
            let old = &tasks[index];
            // Claude run IDs sort in launch order within one task. An unscoped
            // late frame cannot safely update a run with an explicit ID.
            if task.run_id < old.run_id {
                return;
            }
            if task.run_id == old.run_id {
                if matches!(
                    old.status.as_deref(),
                    Some("completed" | "failed" | "stopped" | "killed")
                ) {
                    return;
                }
                task.status = task.status.or_else(|| old.status.clone());
                task.tool_use_id = task.tool_use_id.or_else(|| old.tool_use_id.clone());
                task.parent_task_id = task.parent_task_id.or_else(|| old.parent_task_id.clone());
                task.task_type = task.task_type.or_else(|| old.task_type.clone());
                task.background = task.background.or(old.background);
                task.progress = task.progress.saturating_add(old.progress);
                if task == *old {
                    return;
                }
            }
            tasks.remove(index);
        } else if tasks.len() == 256 {
            tasks.remove(0);
        }
        tasks.push(task.clone());
        drop(activity);
        self.publish(SessionEvent::Task(task));
    }
    pub fn child(&self, id: &str, status: Option<&str>, allow_new: bool) {
        if id.trim().is_empty() || id.len() > 1024 {
            return;
        }
        let mut activity = self.activity.lock().unwrap();
        let children = &mut activity.children;
        let mut child = if let Some(index) = children.iter().position(|c| c.id == id) {
            children.remove(index)
        } else if allow_new {
            if children.len() >= 256 {
                children.remove(0);
            }
            ChildSession {
                id: id.into(),
                status: None,
                updates: 0,
            }
        } else {
            return;
        };
        if let Some(state) = status {
            child.status = Some(state.into());
        } else {
            child.updates = child.updates.saturating_add(1);
        }
        children.push(child);
        drop(activity);
        self.publish(SessionEvent::Child {
            id: id.into(),
            status: status.map(str::to_owned),
        });
    }
    #[cfg(feature = "stdio")]
    pub(super) fn weak(&self) -> broadcast::WeakSender<SessionEvent> {
        self.broadcast.downgrade()
    }
    pub fn subscribe(&self) -> Subscription {
        self.broadcast.subscribe()
    }
    #[cfg(feature = "runtimes")]
    pub fn on_update(
        &mut self,
        session: String,
        send: impl Fn(SessionNotification) + Send + Sync + 'static,
    ) {
        self.updates = Some(UpdateSink {
            session,
            send: Arc::new(send),
        });
    }
    #[cfg(feature = "runtimes")]
    pub fn native(&self, payload: NativePayload<'_>) {
        let Some(sink) = &self.observer else { return };
        let turn = self
            .progress
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .and_then(|tx| tx.borrow().turn_id.clone());
        sink.emit(turn.as_deref(), payload);
    }
    pub fn has_native_observer(&self) -> bool {
        #[cfg(feature = "runtimes")]
        {
            self.observer.is_some()
        }
        #[cfg(not(feature = "runtimes"))]
        {
            false
        }
    }
    pub fn update(&self, build: impl FnOnce() -> SessionUpdate) {
        #[cfg(feature = "runtimes")]
        if self.observer.is_some() {
            let update = build();
            self.native(NativePayload::Update(&update));
            self.redacted(|| update);
            return;
        }
        self.redacted(build);
    }
    fn redacted(&self, build: impl FnOnce() -> SessionUpdate) {
        if let Some(sink) = &self.updates {
            (sink.send)(SessionNotification::new(sink.session.clone(), build()));
        }
    }
    #[cfg(feature = "codex")]
    pub fn text(&self, text: &str) {
        self.update(|| {
            SessionUpdate::AgentMessageChunk(agent_client_protocol::v1::schema::ContentChunk::new(
                text.to_owned().into(),
            ))
        });
        self.publish(SessionEvent::Output { bytes: text.len() });
    }
    pub fn tool(
        &self,
        id: String,
        name: Option<&str>,
        kind: Option<ToolKind>,
        start: bool,
        status: Option<ToolCallStatus>,
        #[cfg(feature = "runtimes")] source: ToolPayload<'_>,
    ) {
        self.record(|s| s.running = true);
        #[cfg(feature = "runtimes")]
        if let Some(sink) = &self.observer {
            let turn_id = match &source {
                ToolPayload::Codex { event, .. } => Some(event.turn_id.as_str()),
                _ => None,
            };
            sink.emit(
                turn_id,
                NativePayload::Tool(NativeTool {
                    id: &id,
                    name,
                    kind,
                    start,
                    status,
                    source,
                }),
            );
        }
        self.redacted(|| {
            if start {
                SessionUpdate::ToolCall(
                    ToolCall::new(id.clone(), name.unwrap_or("Tool"))
                        .kind(kind.unwrap_or(ToolKind::Other))
                        .name(name.map(str::to_owned))
                        .status(status.unwrap_or(ToolCallStatus::InProgress)),
                )
            } else {
                let fields = ToolCallUpdateFields::new()
                    .kind(kind)
                    .status(status)
                    .name(name.map(str::to_owned));
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(id.clone(), fields))
            }
        });
        self.publish(SessionEvent::Tool { id, status });
    }
    #[cfg(feature = "stdio")]
    pub fn usage(&self, snapshot: agent_client_protocol::v1::schema::UsageUpdate) {
        let event = SessionEvent::Context {
            used: snapshot.used,
            capacity: snapshot.size,
        };
        self.update(|| SessionUpdate::UsageUpdate(snapshot));
        self.publish(event);
    }
    pub fn publish(&self, event: SessionEvent) {
        #[cfg(feature = "runtimes")]
        if !matches!(
            event,
            SessionEvent::Tool { .. } | SessionEvent::Output { .. }
        ) {
            self.native(NativePayload::Activity(&event));
        }
        let _ = self.broadcast.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn child_snapshot_is_bounded_and_activity_keeps_the_last_status() {
        let events = Events::default();
        events.child("other", Some("working"), false);
        events.child(&"x".repeat(1025), None, true);
        assert!(events.children().is_empty());
        for i in 0..257 {
            events.child(&i.to_string(), Some("working"), true);
        }
        events.child("1", None, true);
        let children = events.children();
        assert_eq!(children.len(), 256);
        assert_eq!(children[0].id, "2");
        let last = children.last().unwrap();
        assert_eq!(last.id, "1");
        assert_eq!(last.status.as_deref(), Some("working"));
        assert_eq!(last.updates, 1);
    }
}
