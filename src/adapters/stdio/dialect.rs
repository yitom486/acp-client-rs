//! Opt-in interpretation of vendor extensions. Never use a title as authorization.
use super::Review;
use crate::{
    Error,
    adapters::{
        acp_v1::classify,
        events::{Events, Notice, SessionEvent},
    },
};
use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate};
use serde_json::Value;

use super::Dialect;
#[derive(Clone, Copy)]
pub(super) enum Extension {
    Question,
    Plan,
    Child,
}
impl Dialect {
    pub(super) fn client_metadata(self) -> Option<serde_json::Map<String, Value>> {
        (self == Self::OpenCode).then(|| {
            serde_json::Map::from_iter([(
                "opencode/child-session-updates".into(),
                Value::Bool(true),
            )])
        })
    }
    pub(super) fn supports_compact(self) -> bool {
        matches!(self, Self::OpenCode | Self::Antigravity)
    }
    pub(super) fn request(self, method: &str) -> Option<Extension> {
        match (self, method) {
            (Self::Cursor, "cursor/ask_question") => Some(Extension::Question),
            (Self::Cursor, "cursor/create_plan") => Some(Extension::Plan),
            _ => None,
        }
    }
    pub(super) fn notification(self, method: &str) -> Option<Extension> {
        match (self, method) {
            (
                Self::OpenCode,
                "opencode/session/child_update" | "_opencode/session/child_update",
            )
            | (Self::Antigravity, "antigravity/session/child_update") => Some(Extension::Child),
            _ => None,
        }
    }
}

impl Dialect {
    pub(super) fn error(self, error: agent_client_protocol::Error) -> Error {
        if self == Self::DeepSeek {
            let message = error.message.to_ascii_lowercase();
            if [
                "no api key for provider route",
                "deepseek_api_key",
                "unauthorized",
                "authentication required",
                "invalid api key",
                "not signed in",
            ]
            .iter()
            .any(|p| message.contains(p))
                || (message.contains("api key") && message.contains("missing"))
            {
                return Error::AuthenticationRequired;
            }
        }
        classify(error)
    }

    pub(super) fn notice(self, update: &SessionUpdate) -> Option<Notice> {
        let chunk = match update {
            SessionUpdate::AgentMessageChunk(c) => c,
            _ => return None,
        };
        if self == Self::OpenCode {
            let meta = chunk.meta.as_ref()?;
            if meta.get("opencode/retry").is_some_and(Value::is_object) {
                return Some(Notice::Retry);
            }
            return match meta.get("opencode/compaction")?["status"].as_str()? {
                "started" => Some(Notice::Compacting),
                "completed" => Some(Notice::Compacted),
                "failed" => Some(Notice::CompactionFailed),
                _ => None,
            };
        }
        let ContentBlock::Text(content) = &chunk.content else {
            return None;
        };
        let text = content.text.trim();
        match self {
            Self::Cursor
                if matches!(
                    text,
                    "Upgrade your plan to continue" | "Add a payment method to continue"
                ) =>
            {
                Some(Notice::Quota)
            }
            Self::Antigravity if text == "⚠ Model produced invalid output." => {
                Some(Notice::Retry)
            }
            Self::Antigravity if text == "API key not valid. Please pass a valid API key." => {
                Some(Notice::Authentication)
            }
            Self::Antigravity
                if text.len() <= 2048
                    && !text.contains(['\n', '\r'])
                    && [
                        "⚠ Individual quota reached",
                        "⚠ You have exhausted your quota on this model",
                        "⚠ You have exhausted your capacity on this model",
                    ]
                    .iter()
                    .any(|p| text.starts_with(p)) =>
            {
                Some(Notice::Quota)
            }
            _ => None,
        }
    }

    pub(super) fn observe(self, update: &SessionUpdate, events: &Events) {
        let (id, raw) = match update {
            SessionUpdate::ToolCall(call) => (&call.tool_call_id, call.raw_output.as_ref()),
            SessionUpdate::ToolCallUpdate(call) => {
                (&call.tool_call_id, call.fields.raw_output.as_ref())
            }
            _ => return,
        };
        if let Some(code) = raw.and_then(|r| self.exit_code(r)) {
            events.publish(SessionEvent::ShellExit {
                id: id.to_string(),
                code,
            });
        }
    }

    /// Interpret the exit code only. Never infer tool success from shell text.
    pub fn exit_code(self, raw: &Value) -> Option<i32> {
        let code = raw
            .get("exitCode")
            .or_else(|| raw.get("exit_code"))
            .or_else(|| match self {
                Self::OpenCode => raw["metadata"].get("exit"),
                Self::Copilot => raw["contents"]
                    .as_array()?
                    .iter()
                    .find(|v| v["type"] == "shell_exit")?
                    .get("exitCode"),
                _ => None,
            })?;
        i32::try_from(code.as_i64()?).ok()
    }
}

impl Review {
    /// Untrusted Antigravity warning for display by the host. Never a permission grant.
    pub fn security_warning(&self) -> Option<&Value> {
        self.params["options"]
            .as_array()?
            .iter()
            .filter_map(|o| o["_meta"].get("agy.security.warning"))
            .find(|v| v.is_object())
    }

    /// Question-like permissions must never be automatically approved.
    pub fn is_question(&self) -> bool {
        let call = &self.params["toolCall"];
        self.params["kind"] == "question"
            || call["toolCallId"]
                .as_str()
                .is_some_and(|id| id.starts_with("interaction_"))
            || self
                .request
                .options
                .iter()
                .any(|o| o.option_id.to_string() == "__ask_question_skip__")
            || call["rawInput"].get("questions").is_some()
            || call["rawInput"].get("question").is_some()
            || matches!(
                call["name"].as_str(),
                Some("AskUserQuestion" | "ask_user_question" | "ask_user" | "question")
            )
    }
}
impl Dialect {
    pub(super) fn child(p: &Value, session: &str, events: &Events) -> bool {
        if p["rootSessionId"] != session {
            return false;
        }
        let Some(id) = p["childSessionId"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && *s != session)
        else {
            return false;
        };
        let status = match p["type"].as_str() {
            Some("status") => match p["status"].as_str().or_else(|| p["state"].as_str()) {
                Some("running" | "created" | "working") => Some("working"),
                Some("interrupted" | "stopped") => Some("stopped"),
                Some(s @ ("completed" | "failed" | "idle")) => Some(s),
                _ => return false,
            },
            Some("update") if p["update"]["sessionUpdate"].is_string() => None,
            _ => return false,
        };
        events.child(id, status, true);
        true
    }
}
