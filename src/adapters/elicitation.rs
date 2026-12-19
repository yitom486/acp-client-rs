//! Explicit URL elicitation. This client never launches a browser or follows links.
use std::{future::Future, pin::Pin};

// Check before typed deserialization drops fields from the other mode.
pub(super) fn mixed(params: &serde_json::Value) -> bool {
    if params["mode"] == "url" {
        params.get("requestedSchema").is_some()
    } else {
        params.get("url").is_some()
    }
}

/// Untrusted request for the host to display to the user. The URL can be sensitive.
pub struct UrlRequest {
    /// Originating session or thread.
    pub session_id: String,
    /// MCP server when identified by the protocol.
    pub server_name: Option<String>,
    /// Correlation ID supplied by the agent.
    pub elicitation_id: String,
    /// Untrusted explanatory text.
    pub message: String,
    /// Parsed HTTPS URL. A host must still confirm the destination with the user.
    pub url: url::Url,
}

impl UrlRequest {
    pub(super) fn parse(
        session_id: &str,
        server: Option<&str>,
        id: &str,
        message: &str,
        raw: &str,
    ) -> Option<Self> {
        let (scheme, rest) = raw.split_once("://")?;
        if !scheme.eq_ignore_ascii_case("https")
            || raw
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
            || rest
                .split(['/', '?', '#'])
                .next()
                .is_none_or(|a| a.is_empty() || a.contains('@'))
            || id.trim().is_empty()
            || message.trim().is_empty()
            || session_id.trim().is_empty()
        {
            return None;
        }
        let url = url::Url::parse(raw).ok()?;
        if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
            return None;
        }
        Some(Self {
            session_id: session_id.into(),
            server_name: server.map(str::to_owned),
            elicitation_id: id.into(),
            message: message.into(),
            url,
        })
    }
}

/// Result of asking the user about an external interaction. Contains no form fields.
pub enum UrlDecision {
    /// The user explicitly agreed to proceed. Does not imply remote completion.
    Accept,
    /// The user explicitly declined.
    Decline,
    /// Dismissed, interrupted or not supported.
    Cancel,
}
type Reply = Pin<Box<dyn Future<Output = UrlDecision> + Send>>;
pub(super) type Handler = Box<dyn Fn(UrlRequest) -> Reply + Send + Sync>;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn url_requests_reject_embedded_credentials_and_ambiguous_destinations() {
        for raw in [
            "javascript:alert(1)",
            "file:///tmp/path",
            "http://example.test",
            "https://user:pwd@example.test/",
            "https://@example.test",
            "https:///example.test",
            "https://example.test\\@other",
            "https://ex\nample.test",
        ] {
            assert!(UrlRequest::parse("s", None, "id", "visit", raw).is_none());
        }
    }
}
