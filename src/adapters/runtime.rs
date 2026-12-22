//! Built-in runtime IDs and side-effect-free discovery. Launch only trusted programs.
mod catalog;
#[cfg(feature = "runtimes")]
mod claude;
#[cfg(feature = "runtimes")]
mod claude_mcp;
#[cfg(feature = "runtimes")]
pub use session::{FileCheckpoint, FileRewindResult};
#[cfg(feature = "runtimes")]
mod pi;
pub use catalog::{BUILTINS, Dialect, LEGACY_ACP, Protocol, Runtime, lookup};
#[cfg(feature = "runtimes")]
mod capabilities;
#[cfg(feature = "runtimes")]
mod execution;
#[cfg(feature = "runtimes")]
pub use capabilities::{Capability, CapabilitySnapshot, Feature, Support};
#[cfg(feature = "runtimes")]
mod group;
#[cfg(feature = "runtimes")]
pub use super::events::{Delivery, Execution, Outcome};
#[cfg(feature = "runtimes")]
pub use execution::{TurnFuture, TurnHandle, TurnReport};
#[cfg(feature = "runtimes")]
mod native;
#[cfg(feature = "runtimes")]
mod native_event;
#[cfg(feature = "runtimes")]
pub(super) use native_event::NativeSink;
#[cfg(feature = "runtimes")]
pub use native_event::{NativeEvent, NativePayload, NativeTool, ToolPayload};
#[cfg(feature = "runtimes")]
mod session;
#[cfg(feature = "runtimes")]
pub use group::{Cancellation, SessionGroup, SessionState};
#[cfg(feature = "runtimes")]
mod tools;
#[cfg(feature = "runtimes")]
pub use agent_client_protocol::v1::schema::{
    AgentCapabilities, AuthStatusRequest, AuthStatusResponse, CancelNotification,
    CloseSessionRequest, CloseSessionResponse, ListSessionsRequest, ListSessionsResponse,
    LoadSessionRequest, LoadSessionResponse, NewSessionRequest, NewSessionResponse, PromptRequest,
    PromptResponse, QuotaStatusRequest, QuotaStatusResponse, ResumeSessionRequest,
    ResumeSessionResponse, SessionArchiveFilter, SessionCapabilities, SessionConfigOptionValue,
    SessionId, SessionInfo, SessionNotification, SessionUpdate, StopReason,
    UnarchiveSessionRequest, UnarchiveSessionResponse, Usage,
};
#[cfg(feature = "runtimes")]
pub use session::{Controls, Launch, Session, Turn, UsageSnapshot};
use std::{
    env,
    path::{Path, PathBuf},
};
#[cfg(feature = "runtimes")]
pub use tools::{ClaudeApproval, NativeTools};

/// Search absolute PATH entries for the requested executable name, in order.
/// Relative paths and implicit working-directory searches are excluded. A host
/// must approve the resulting path before passing it to a probe or session.
pub fn find_program(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    resolve(name, &paths)
}

fn resolve(name: &str, paths: &std::ffi::OsStr) -> Option<PathBuf> {
    if name.trim().is_empty()
        || Path::new(name).file_name()? != name
        || name.contains(['/', '\\', '\0'])
    {
        return None;
    }
    let absolute = env::join_paths(env::split_paths(paths).filter(|p| p.is_absolute())).ok()?;
    if absolute.is_empty() {
        return None;
    }
    which::which_in_global(name, Some(absolute))
        .ok()?
        .find(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolution_ignores_relative_entries_and_never_launches_a_program() {
        let current = env::current_exe().unwrap();
        let name = current.file_name().unwrap().to_str().unwrap();
        let paths = env::join_paths([Path::new("."), current.parent().unwrap()]).unwrap();
        assert_eq!(resolve(name, &paths).as_deref(), Some(current.as_path()));
        assert!(resolve(name, ".".as_ref()).is_none());
        assert!(resolve("../agent", &paths).is_none());
        assert!(resolve(current.to_str().unwrap(), &paths).is_none());
    }
}
