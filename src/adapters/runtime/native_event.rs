//! Opt-in, scoped observation for trusted hosts. Payloads may contain secrets.
use super::{Execution, Protocol, SessionUpdate, TurnReport};
use crate::{
    Error,
    adapters::{
        codex,
        events::{SessionEvent, ToolCallStatus, ToolKind},
    },
};
use serde_json::Value;
use std::sync::Arc;

/// One synchronous observation. Copy only fields you need before returning.
/// Native IDs are local to the originating connection. Separate groups can reuse IDs.
#[non_exhaustive]
pub struct NativeEvent<'a> {
    /// Actual session ID in this connection.
    pub session_id: &'a str,
    /// Protocol selected by the launch.
    pub protocol: Protocol,
    /// Native turn ID when known.
    pub turn_id: Option<&'a str>,
    /// May include private arguments, files and tool output. Never log wholesale.
    pub payload: NativePayload<'a>,
}

/// Live data delivered without an intermediate queue or replay.
#[non_exhaustive]
pub enum NativePayload<'a> {
    /// Non-tool update from the same stream as on_update, including public text and plans.
    Update(&'a SessionUpdate),
    /// One invocation or incremental update, including the native payload.
    Tool(NativeTool<'a>),
    /// Additional Codex details, including patch replacements, diffs and public summaries.
    CodexDetail(&'a codex::TurnDetail<'a>),
    /// Session metadata such as child/task state, retries and shell exits.
    /// Output byte counts and tool status are omitted in favor of Update and Tool.
    Activity(&'a SessionEvent),
    /// Once when a start_turn future resolves, including transport errors.
    /// Dropping the future produces no callback. Check the handle in that case.
    Finished {
        /// Last observed delivery evidence, including unknown outcomes.
        execution: &'a Execution,
        /// The same success or failure returned by the future.
        result: Result<&'a TurnReport, &'a Error>,
    },
}

/// Shared ACP metadata alongside the original provider data. Updates can be sparse.
#[non_exhaustive]
pub struct NativeTool<'a> {
    /// Correlate within this session and turn.
    pub id: &'a str,
    /// Provider name when present on this frame.
    pub name: Option<&'a str>,
    /// ACP category if known.
    pub kind: Option<ToolKind>,
    /// True for a tool start, false for subsequent frames.
    pub start: bool,
    /// No change implied when absent.
    pub status: Option<ToolCallStatus>,
    /// Original tool data. Contents are untrusted.
    pub source: ToolPayload<'a>,
}

/// Provider payloads scoped to one tool. No enclosing assistant transcript.
#[non_exhaustive]
pub enum ToolPayload<'a> {
    /// SDK ToolCall or ToolCallUpdate, including raw input, output and diff content.
    Acp(&'a SessionUpdate),
    /// App Server tool activity.
    Codex {
        /// Scoped item ID and typed progress or output.
        event: &'a codex::ToolEvent,
        /// Start or completion item. Child transcripts and prompts are excluded.
        item: Option<&'a Value>,
    },
    /// Claude tool_use or tool_result content block.
    Claude {
        /// The single block including input or result content.
        block: &'a Value,
        /// Native tool_use_result when attributable to this one result.
        result: Option<&'a Value>,
        /// Message ID when supplied.
        message_id: Option<&'a str>,
        /// Stream message UUID when supplied.
        uuid: Option<&'a str>,
    },
    /// Top-level Claude tool_progress frame.
    ClaudeProgress(&'a Value),
    /// Pi tool_execution_start, tool_execution_update or tool_execution_end frame.
    Pi(&'a Value),
}

pub(super) type Handler = Arc<dyn Fn(NativeEvent<'_>) + Send + Sync>;

#[derive(Clone)]
pub(in crate::adapters) struct NativeSink {
    pub(super) session: String,
    pub(super) protocol: Protocol,
    pub(super) send: Handler,
}

impl NativeSink {
    pub(in crate::adapters) fn emit(&self, turn_id: Option<&str>, payload: NativePayload<'_>) {
        (self.send)(NativeEvent {
            session_id: &self.session,
            protocol: self.protocol,
            turn_id,
            payload,
        });
    }

    pub(super) fn finish(&self, execution: &Execution, result: &Result<TurnReport, Error>) {
        self.emit(
            execution.turn_id.as_deref(),
            NativePayload::Finished {
                execution,
                result: result.as_ref(),
            },
        );
    }
}
